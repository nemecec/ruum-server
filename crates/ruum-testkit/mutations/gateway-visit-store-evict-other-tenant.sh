# A full shared visit map lets go another tenant's oldest entry (card REPORT-5, migration 0046;
# backlog T-234). Security rule: the visits of one tenant never end another tenant's entries of
# the shared visit map, on any gateway replica.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_visit_put evicts another tenant's entry from a full map"
FILE="migrations/0046_gateway_visit_map.sql"
PERL='s/where e\.tenant_id = v_t order by e\.seq limit 1\)/order by e.seq limit 1)/'
TESTS="-p ruum-gateway --test visit_store_pg"
PLACEHOLDER=0
