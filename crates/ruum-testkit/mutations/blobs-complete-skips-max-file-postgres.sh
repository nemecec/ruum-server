# The commit of content checks only the storage quota again, not the largest file of the plan (card
# FILESAFE2). Rule: both plan limits are checked again under the limit lock.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres complete_upload_since does not check the largest file of the plan again"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/logic::check_limits\(&limits, used, locked_target\.size_bytes, manifest\.size\)/logic::check_storage(\&limits, used, locked_target.size_bytes, manifest.size)/;s/logic::check_limits\(&limits, used, 0, manifest\.size\)/logic::check_storage(\&limits, used, 0, manifest.size)/'
TESTS="-p ruum-core --test upload_plan_limits postgres_a_smaller_plan_refuses_a_larger_file_at_the_commit -- --exact"
PLACEHOLDER=0
