# A MERGE that updates follows the approval rule of an UPDATE (MERGE-UPDATE).
DESCRIPTION="a MERGE that updates every row asks nobody"
FILE="crates/ruum-core/src/databases/query/postgres_mask.rs"
PERL='s/\(updates, ApprovalReason::UpdateWithoutWhere\)/(false \&\& updates, ApprovalReason::UpdateWithoutWhere)/'
TESTS="-p ruum-core --lib matched_updates_need_a_target_condition"
PLACEHOLDER=0
