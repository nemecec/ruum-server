# The shared limit windows never fill (card GW-SHARED, migration 0045). Security rule: design
# 9.7 and decision 0006-19: reports and handoffs are limited per visitor, app and tenant over
# all gateway replicas together.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_report_admit counts every request as the first of its window"
FILE="migrations/0076_gateway_report_state_guards.sql"
PERL='s/set count = w\.count \+ 1/set count = 1/'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
