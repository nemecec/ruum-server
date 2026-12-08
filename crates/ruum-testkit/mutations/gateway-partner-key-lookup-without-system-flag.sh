# The partner key lookup function runs without the system flag (card B-3a). Security rule:
# docs/STEP3.md "System lookups": the narrow SECURITY DEFINER lookup sets ruum.system only for
# its own body. Without it, forced row-level security hides every row.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_partner_key_lookup runs without the system flag"
FILE="migrations/0038_partner_key_lookup.sql"
PERL='s/perform set_config\(\x27ruum\.system\x27, \x27on\x27, true\);/perform set_config(\x27ruum.system\x27, \x27off\x27, true);/'
TESTS="-p ruum-gateway --test host_lookup_pg"
PLACEHOLDER=0
