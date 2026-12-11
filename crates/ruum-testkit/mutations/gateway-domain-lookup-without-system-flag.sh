# The custom-domain lookup runs without the system flag (card W-5). Security rule:
# docs/STEP3.md "System lookups": the narrow SECURITY DEFINER lookup sets `ruum.system` for its
# own body only so the gateway needs no general system access.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_app_domain_lookup runs without the system flag"
FILE="migrations/0038_app_custom_domains.sql"
PERL='s/perform set_config\(\x27ruum\.system\x27, \x27on\x27, true\);/perform set_config(\x27ruum.system\x27, \x27off\x27, true);/'
TESTS="-p ruum-gateway --test host_lookup_pg"
PLACEHOLDER=0
