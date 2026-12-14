-- API bindings between apps (card B-3b with G-3; design 9.10; decision 0006-3 and 0006-5).
--
-- Expand / relax only (design 12.7, decision 42): the previous release never wrote `kind = 'api'`
-- rows to `app_bindings` (API bindings returned `409 bindings_not_ready` before card B-3b) and no
-- reader depends on `cardinality(scopes) > 0` for preview rows.
--
-- Why: a preview of a calling app gets only the scopes that the called API lists in
-- `preview_scopes` (decision 0006-5). When the called API has no `preview_scopes` (or none of the
-- requested scopes are in `preview_scopes`), the preview's API binding row records the resolved
-- `target_node_id` and `api` with an empty `scopes` array (zero `app_api_scope` tuples, so the
-- preview cannot call the API) while `publishAppDeployment` and `app_approvals` still bind to the
-- exact target node resolved at preview time. Live API bindings (`principal_id = app_node_id`)
-- always require at least one scope (enforced by `app.schema.json` `minItems: 1` and the check
-- constraint below).

do $$
declare
    c record;
begin
    for c in
        select conname
        from pg_constraint
        where conrelid = 'public.app_bindings'::regclass
          and contype = 'c'
          and pg_get_constraintdef(oid) like '%cardinality(scopes)%'
    loop
        execute format('alter table public.app_bindings drop constraint %I', c.conname);
    end loop;
end
$$;

alter table public.app_bindings
    add constraint app_bindings_live_api_scopes_check
    check (kind <> 'api' or principal_id <> app_node_id or cardinality(scopes) > 0);
