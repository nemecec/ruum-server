# The commit of content checks only the storage quota again, not the largest file of the plan (card
# FILESAFE2). Rule: both plan limits are checked again under the limit lock.
DESCRIPTION="The memory store does not check the largest file of the plan again at a commit"
FILE="crates/ruum-core/src/blobs/memory.rs"
PERL='s/logic::check_limits(\(&limits, used, old_size, new_size\)\?;\n        Ok\(hold\))/logic::check_storage$1/'
TESTS="-p ruum-core --test upload_plan_limits memory_a_smaller_plan_refuses_a_larger_file_at_the_commit -- --exact"
PLACEHOLDER=0
