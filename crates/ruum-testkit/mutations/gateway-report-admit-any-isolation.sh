# ruum_gateway_report_admit_v2 accepts repeatable read or serializable transactions where its
# counts can read a stale snapshot (card GATEWAY-LOAD, backlog T-340, migration 0076).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_report_admit_v2 runs under non-read-committed isolation"
FILE="migrations/0076_gateway_report_state_guards.sql"
PERL='s/    if current_setting\(\x27transaction_isolation\x27\) <> \x27read committed\x27 then\n        raise exception \x27ruum_gateway_report_admit: read committed only\x27 using errcode = \x2725001\x27;/    if false then\n        raise exception \x27ruum_gateway_report_admit: read committed only\x27 using errcode = \x2725001\x27;/'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
