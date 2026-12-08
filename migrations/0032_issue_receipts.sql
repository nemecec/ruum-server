-- Issue receipts, reveal requests, revealed values, and reveal-request mail (card X-2;
-- docs/DESIGN.md 9.7; docs/STEP3.md "Issues and reports" and "System lookups"; decision 0006-15,
-- 0006-19, answer 24).
--
-- Expand only (design 12.7, decision 42): nullable or defaulted columns on `issue_reports`, two
-- indexes, one `SECURITY DEFINER` narrow system lookup function, and widened check constraints on
-- `mail_outbox` for `issue_reveal` mail. The previous release reads and writes none of the new
-- columns or the new mail kind.

-- 1. Columns on `issue_reports` for receipt expiry, reporter-authored title (so `resolveIssueReceipt`
--    never leaks edits made by others to `issue.content.title`), revealed values (stored only on
--    this issue's report, never copied or published), fields the reporter refused (cannot be
--    asked again), and the locators of the encrypted raw copies.
alter table issue_reports
    add column if not exists receipt_expires_at timestamptz,
    add column if not exists report_title text not null default '',
    add column if not exists revealed jsonb not null default '{}'::jsonb,
    add column if not exists refused_fields text[] not null default '{}',
    -- The O-3b record locators (`RecordId`: id, time, trace_id, available_fields) of the
    -- attached records, from the gateway's trusted visit-to-record map (card G-4). The raw copy
    -- is found and decrypted only through them.
    add column if not exists raw_records jsonb not null default '[]'::jsonb,
    -- The O-3b hold must follow the last committed status (released when closed, held until
    -- `raw_copy_hold_until` when open). A close or reopen sets `raw_hold_sync_due` and counts
    -- `raw_hold_gen` up in the status write. A sync claims a ticket (`raw_hold_sync_seq`) with
    -- the state it reads, applies it to O-3b without holding a lock, and clears the flag only
    -- when no status change, no later claim, no other finish (`raw_hold_sync_fin`) came in
    -- between and no other claim is open (`raw_hold_sync_open`); else the flag stays set and the
    -- report sweep syncs again. Open claims older than 10 minutes
    -- (`raw_hold_sync_open_since`) count as abandoned (a crash between claim and finish).
    add column if not exists raw_hold_sync_due boolean not null default false,
    add column if not exists raw_hold_gen bigint not null default 0,
    add column if not exists raw_hold_sync_seq bigint not null default 0,
    add column if not exists raw_hold_sync_fin bigint not null default 0,
    add column if not exists raw_hold_sync_open integer not null default 0,
    add column if not exists raw_hold_sync_open_since timestamptz;

create index if not exists issue_reports_hold_sync_idx
    on issue_reports (tenant_id, issue_node_id) where raw_hold_sync_due;

-- 2. Indexes for the `reporter_email` deletion sweep (30 days after close) and for listing
--    reveal requests of an issue.
create index if not exists issue_reports_email_delete_idx
    on issue_reports (reporter_email_delete_at)
    where reporter_email is not null and reporter_email_delete_at is not null;

create index if not exists issue_reveal_requests_issue_idx
    on issue_reveal_requests (tenant_id, issue_node_id, created_at);

-- 3. Narrow system lookup "receipt token to report" (`docs/STEP3.md` "System lookups"; card X-2):
--    takes the 32-byte SHA-256 hash of a receipt token, uses `issue_reports_receipt_idx`, and
--    returns only `(tenant_id, issue_node_id)` for a live (not trashed) issue whose receipt token
--    has not expired. Returns zero rows for both unknown and expired tokens in the same single
--    index lookup. Runs as `security definer` with `search_path = pg_catalog, pg_temp` and
--    restores `ruum.system` before returning (as `ruum_app_host_lookup` in migration 0013).
create or replace function ruum_issue_receipt_lookup(p_token_hash bytea)
returns table (tenant_id uuid, issue_node_id uuid)
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
begin
    if p_token_hash is null or octet_length(p_token_hash) <> 32 then
        return;
    end if;
    perform set_config('ruum.system', 'on', true);
    return query
        select r.tenant_id, r.issue_node_id
        from public.issue_reports r
        join public.nodes n
          on n.tenant_id = r.tenant_id
         and n.id = r.issue_node_id
         and n.trashed_at is null
        where r.receipt_token_hash = p_token_hash
          and (r.receipt_expires_at is null or r.receipt_expires_at > now());
    perform set_config('ruum.system', coalesce(v_before, ''), true);
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

revoke all on function ruum_issue_receipt_lookup(bytea) from public;

-- The serving pods connect as `ruum_app` (deploy/staging/k8s/sql/ruum-runtime-grants.sql), which
-- owns nothing: it gets EXECUTE on this one function, when the role exists. In the dev stack and
-- the tests the server connects as the owner.
do $$
begin
    if exists (select 1 from pg_roles where rolname = 'ruum_app') then
        execute 'grant execute on function ruum_issue_receipt_lookup(bytea) to ruum_app';
    end if;
end
$$;

-- 4. Allow `issue_reveal` rows in `mail_outbox` (with `node_id` = the issue node, and
--    `invitation_id` null). Existing rows stay valid.
alter table mail_outbox drop constraint mail_outbox_kind_check;
alter table mail_outbox add constraint mail_outbox_kind_check
    check (kind in ('share', 'invitation', 'issue_reveal'));

alter table mail_outbox drop constraint mail_outbox_check;
alter table mail_outbox add constraint mail_outbox_check
    check ((kind in ('share', 'issue_reveal')) = (node_id is not null));
