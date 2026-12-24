# The check before the lock refuses a visitor whose window has ended (card GATEWAY-LOAD, backlog
# T-344, migration 0087). Rule: a new window starts at once.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the check before the lock also reads ended windows"
FILE="migrations/0087_gateway_report_state_guards.sql"
PERL='s/\n              and w\.window_start > clock_timestamp\(\) - v_window;/;/'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
