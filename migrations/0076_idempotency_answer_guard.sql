-- Stored answers hold no rows of a tenant's database and no OAuth code (card IDEMP-1, WEB-2 and
-- AUTH-8).
--
-- `idempotency_keys.response_body` kept the answer of every write with an `Idempotency-Key` for
-- 24 hours. For `queryDatabase` that was up to 4 MiB of rows of the tenant's own database, in
-- clear, in the platform database that all tenants share. For `oauthConsent` it was the URL with
-- the one-time code. This release stores neither (`ruum_api::auth::idempotency`), but a server
-- of the previous release still writes them during the rollout, and after a rollback. This
-- trigger holds the rule for both releases: it puts `409 conflict` in the place of such an
-- answer, as the server does for a secret that is shown only once. The key stays taken, so a
-- retry never writes a second time.
--
-- What is not kept:
-- - the answer of `queryDatabase`, unless it is a result without rows, or already a `409`;
--   an error text can quote a value of the statement, and an answer that is not JSON is not kept
--   either;
-- - the answer of an approved or denied consent;
-- - an answer of more than 256 KiB (`identity::idempotency::MAX_STORED_BODY`).
--
-- Expand only (design 12.7, decision 42): the previous release keeps working. Its MCP server and
-- CLI make a new key for each call, so they never see the `409`. A later release may drop the
-- trigger (contract) once no release without the rule can run.
--
-- This migration changes no row that exists. Such rows end with their key within 24 hours, and
-- until then the server never gives an answer with rows or a code out
-- (`identity::idempotency::replayable`, the same rule as this trigger).

create function ruum_idempotency_answer()
returns trigger
language plpgsql
set search_path = pg_catalog, pg_temp
as $$
declare
    keep boolean := true;
begin
    if octet_length(new.response_body) > 262144 then
        keep := false;
    elsif new.path = '/v1/oauth/consent' then
        keep := coalesce(new.status_code >= 400, false);
    elsif new.path ~ '^/v1/databases/[^/]+/query$' and new.status_code is distinct from 409 then
        begin
            keep := coalesce(
                new.status_code = 200
                and convert_from(new.response_body, 'UTF8')::jsonb -> 'rows' = '[]'::jsonb,
                false);
        exception when others then
            keep := false;
        end;
    end if;
    if not keep then
        new.status_code := 409;
        new.response_headers := '[["content-type", "application/json"]]'::jsonb;
        new.response_body := convert_to(
            '{"error":{"code":"conflict","message":"the first request with this Idempotency-Key '
            || 'has ended; its answer is not kept","hint":"read the resource to find what the '
            || 'first request did; use a new key for a new request"}}', 'UTF8');
    end if;
    return new;
end
$$;

create trigger idempotency_keys_answer
    before insert or update of response_body on idempotency_keys
    for each row
    when (new.response_body is not null)
    execute function ruum_idempotency_answer();
