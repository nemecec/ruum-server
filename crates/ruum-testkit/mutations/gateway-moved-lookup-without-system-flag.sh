# The moved-page lookup runs without the system flag (card ADDR-1). Security rule: docs/STEP3.md
# "System lookups": each lookup is a narrow SECURITY DEFINER function that sets the system flag for
# its own body only. The mutated function finds nothing under row-level security.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_app_moved_lookup runs without the system flag"
FILE="migrations/0027_app_address_reuse.sql"
PERL='s/perform set_config\(\x27ruum\.system\x27, \x27on\x27, true\);/perform set_config(\x27ruum.system\x27, \x27off\x27, true);/'
TESTS="-p ruum-gateway --test host_lookup_pg"
PLACEHOLDER=0
