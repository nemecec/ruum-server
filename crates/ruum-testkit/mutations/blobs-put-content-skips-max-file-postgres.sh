# The commit of content checks only the storage quota again, not the largest file of the plan (card
# FILESAFE2). Rule: both plan limits are checked again under the limit lock.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres put_content does not check the largest file of the plan again at its commit"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/(return Err\(logic::precondition_failed\(\)\);\n        \}\n        logic::)check_limits(\(&limits, used, n\.size_bytes, data\.len\(\) as u64\))/$1check_storage$2/'
TESTS="-p ruum-core --test upload_plan_limits postgres_a_smaller_plan_refuses_a_larger_file_at_the_commit -- --exact"
PLACEHOLDER=0
