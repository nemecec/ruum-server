# Matched deletion requires a target condition or a decision.
DESCRIPTION="Matched deletion requires a target condition or a decision."
FILE="crates/ruum-core/src/databases/query/postgres_mask.rs"
PERL='s/&& merge_needs_approval\(engine, sql, reason, &is_column\)/\&\& !merge_needs_approval(engine, sql, reason, \&is_column)/'
TESTS="-p ruum-core --lib matched_deletions_need_a_target_condition"
PLACEHOLDER=0
