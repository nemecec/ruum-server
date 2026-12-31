# The core looks up the sandbox of a job without asking the usage caps (cards R-5 and I-8; Kimi
# review of the integrated run 41, finding 1): the lookup wakes the app of a capped space.
DESCRIPTION="the address of a job is given in a space over its usage cap"
FILE="crates/ruum-core/src/apps/jobs/mod.rs"
PERL='s/(if let Err\(refused\) = self\.runtime\.serving_or_why\(&caller\)\.await\?) (\{\s+return no\(Self::why\(refused\)\);\s+\}\s+self\.locate)/$1 \&\& refused != Refusal::OverLimit $2/'
TESTS="-p ruum-runtime-api --test t6_world jobs::a_job_never_wakes_a_space_over_its_usage_cap -- --exact"
PLACEHOLDER=0
