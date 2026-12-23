# A full shared map of report codes or sessions lets go another tenant's oldest entry (card
# GW-SHARED, migration 0045; backlog T-234). Security rule: the visitors of one tenant never
# cancel another tenant's handoff codes or report sessions, on any gateway replica.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_report_put evicts another tenant's entry from a full map"
FILE="migrations/0076_gateway_report_state_guards.sql"
PERL='s/where p\.kind = p_kind and p\.tenant_id = p_tenant\n/where p.kind = p_kind\n/'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
