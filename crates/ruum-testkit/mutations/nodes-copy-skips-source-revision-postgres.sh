# Rule: a copy of one revision copies nothing at another. Needs DATABASE_URL.
DESCRIPTION="the Postgres copy does not compare the revision of the source"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/if n == id \{\n(\s*rules::check_revision\(&row\.node, if_revision\))/if false \&\& n == id {\n$1/'
TESTS="-p ruum-core --lib nodes::conformance"
PLACEHOLDER=0
