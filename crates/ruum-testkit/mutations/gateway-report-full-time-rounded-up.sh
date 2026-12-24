# The time that a full bucket stays full is rounded up past the end of its window (card GATEWAY-LOAD,
# backlog T-344, migration 0087). Rule: nobody is refused after the window ended.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the time left of a full window is rounded up to a second"
FILE="migrations/0087_gateway_report_state_guards.sql"
PERL='s/(a gateway that keeps.*?)(floor\(extract\(epoch from \(v_start \+ v_window - clock_timestamp\(\)\)\) \* 1000\))/$1ceil(extract(epoch from (v_start + v_window - clock_timestamp()))) * 1000/s'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
