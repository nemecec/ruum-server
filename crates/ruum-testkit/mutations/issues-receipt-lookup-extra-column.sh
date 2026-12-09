# The receipt lookup function returns another column (card X-2). Security rule: docs/STEP3.md
# "System lookups": each narrow function returns only IDs, never general system access; the
# receipt lookup returns only `(tenant_id, issue_node_id)`.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_issue_receipt_lookup returns the reporter's e-mail too"
FILE="migrations/0033_issue_receipts.sql"
PERL='s/returns table \(tenant_id uuid, issue_node_id uuid\)/returns table (tenant_id uuid, issue_node_id uuid, reporter_email text)/; s/select r\.tenant_id, r\.issue_node_id\n/select r.tenant_id, r.issue_node_id, r.reporter_email\n/'
TESTS="-p ruum-core --lib issues::postgres::tests::pg_receipt_lookup_returns_only_ids_and_sets_the_flag -- --exact"
PLACEHOLDER=0
