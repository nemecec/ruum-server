# ruum_gateway_report_admit_v2 skips the lock-free pre-check and takes the global advisory
# lock even for already-full buckets (card GATEWAY-LOAD, backlog T-344, migration 0076).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_report_admit_v2 skips the lock-free room pre-check"
FILE="migrations/0076_gateway_report_state_guards.sql"
PERL='s/        if found and v_count >= p_maxes\[i\] then/        if false then/'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
