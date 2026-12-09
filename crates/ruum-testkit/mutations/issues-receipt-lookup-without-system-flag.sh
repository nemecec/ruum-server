# The receipt lookup function runs without the system flag (card X-2). Security rule:
# docs/STEP3.md "System lookups": the lookup is a narrow SECURITY DEFINER function that sets the
# system flag for its own body only; without it the serving role would need general system
# access. Under FORCE row-level security the mutated function finds nothing for a role that is
# not a superuser (CI); the test also reads the function body.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_issue_receipt_lookup runs without the system flag"
FILE="migrations/0033_issue_receipts.sql"
PERL='s/perform set_config\(\x27ruum\.system\x27, \x27on\x27, true\);/perform set_config(\x27ruum.system\x27, \x27off\x27, true);/'
TESTS="-p ruum-core --lib issues::postgres::tests::pg_receipt_lookup_returns_only_ids_and_sets_the_flag -- --exact"
PLACEHOLDER=0
