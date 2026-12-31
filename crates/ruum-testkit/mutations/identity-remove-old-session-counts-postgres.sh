# A removal from a session that is not fresh counts for the person (card A-34).
# Rule: only a fresh session uses up the removals of its person. Needs DATABASE_URL.
DESCRIPTION="postgres remove_identity counts before it looks at the session"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/refuse_old_session\(self, user, session\)\.await\?;//'
TESTS="-p ruum-core --lib identity::tests::postgres_identity_changes_need_a_fresh_sign_in -- --exact"
PLACEHOLDER=0
