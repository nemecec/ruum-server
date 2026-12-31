# The export asks only at its start whether the caller is an admin (card PROVSAFE).
DESCRIPTION="a former admin reads on"
FILE="crates/ruum-api/src/routes/audit.rs"
PERL='s/audit::require_admin\(self\.tenants\.as_ref\(\), &self\.ctx\)\.await\?;/let _ = \&self.tenants;/'
TESTS="-p ruum-api --lib routes::audit::tests::an_export_ends_when_the_caller_is_no_admin_any_more -- --exact"
PLACEHOLDER=0
