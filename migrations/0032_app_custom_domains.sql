-- Custom domains of web apps (card W-5; docs/STEP3.md "Host names and slugs", "System lookups"
-- and card W-5; decision 0006-1, 0006-12, 0006-16; design 9.5).
--
-- Expand only (design 12.7, decision 42): five nullable columns on `app_domains`, one check added
-- `not valid`, two partial indexes, and one narrow `SECURITY DEFINER` system lookup function. The
-- previous release never reads the new columns and never calls the new function.
--
-- 1. `txt_token`: the verification token to place in `_ruum-challenge.<host>` so `listAppDomains`
--    can show the DNS records while DNS is pending or active. The verifier still compares
--    `SHA-256(record)` against `txt_token_hash` in constant time. The token is public DNS data,
--    never a secret credential.
-- 2. `last_checked_at`: when the DNS verifier last checked the domain (pending checks and daily
--    re-checks of active domains).
-- 3. `txt_missing_since`: when an active domain's TXT record was first observed missing during a
--    daily re-check. Cleared when the TXT record is seen again; after 3 days missing, the domain
--    moves back to `pending_dns` and the gateway stops serving it.
-- 4. `activated_at`: when the domain first moved from `pending_certificate` to `active` (kept
--    when a revoked domain is activated again, so the certificate is charged once).
-- 5. `ruum_app_domain_lookup(p_host text)`: the narrow system lookup "custom domain to app" of
--    the gateway (as `ruum_app_host_lookup`, migration 0013): `SECURITY DEFINER`, the system flag
--    for its own body only, a fixed `search_path`, returning only `(tenant_id, app_node_id)` for
--    a host in state `active` whose app node is not in the trash. Execute is granted only to
--    `ruum_gateway`.
-- 6. `last_attempt_at`: when the verifier last asked DNS and got no answer (timeout, SERVFAIL).
--    No proof: only the due queue uses it, so rows that never answer take turns with the others.
--
-- `last_checked_at` of an `active` row is the time of its last answered re-check, which looks at
-- both the TXT and the CNAME record.

alter table app_domains add column txt_token text;
alter table app_domains add column last_checked_at timestamptz;
alter table app_domains add column txt_missing_since timestamptz;
alter table app_domains add column activated_at timestamptz;
alter table app_domains add column last_attempt_at timestamptz;

alter table app_domains add constraint app_domains_txt_token_check
    check (txt_token is null or char_length(txt_token) between 22 and 128) not valid;

create index app_domains_pending_expiry_idx on app_domains (pending_expires_at)
    where state in ('pending_dns', 'pending_certificate');

create index app_domains_verify_idx on app_domains (state, last_checked_at)
    where state in ('pending_dns', 'pending_certificate', 'active');

create function ruum_app_domain_lookup(p_host text)
returns table (tenant_id uuid, app_node_id uuid)
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
begin
    perform set_config('ruum.system', 'on', true);
    return query
        select d.tenant_id, d.app_node_id
        from public.app_domains d
        join public.apps a on a.tenant_id = d.tenant_id and a.node_id = d.app_node_id
        join public.nodes n on n.tenant_id = a.tenant_id and n.id = a.node_id
            and n.trashed_at is null
        where d.host = p_host
          and d.state = 'active';
    perform set_config('ruum.system', coalesce(v_before, ''), true);
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

revoke all on function ruum_app_domain_lookup(text) from public;

-- The gateway's role may execute the custom-domain lookup too (and still nothing else). A
-- migration runner without the role skips the grant; the deployment grants it (as for 0013 and
-- 0029).
do $$
begin
    if exists (select 1 from pg_roles where rolname = 'ruum_gateway') then
        execute 'grant execute on function ruum_app_domain_lookup(text) to ruum_gateway';
    end if;
end
$$;
