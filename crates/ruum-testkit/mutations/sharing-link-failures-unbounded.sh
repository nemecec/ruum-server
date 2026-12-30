# Rule: share-link password failure table caps live entries and fails closed when full.
DESCRIPTION="share-link FailureTable::check allows unbounded table growth"
FILE="crates/ruum-core/src/sharing/rules.rs"
PERL='s/if self\.entries\.len\(\) >= self\.max_entries \{\n(\s+)return Err\(link_password_rate_limited\(\)\);/if false \&\& self.entries.len() >= self.max_entries {\n${1}return Err(link_password_rate_limited());/'
TESTS="-p ruum-core --lib sharing::rules::tests::failure_table_stays_bounded_and_prunes_after_window -- --exact"
PLACEHOLDER=0
