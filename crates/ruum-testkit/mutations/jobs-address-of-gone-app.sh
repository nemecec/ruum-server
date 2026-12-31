# The core gives the address of a run whose app is in the trash or suspended (card R-5; the
# independent Kimi review, finding 1): `address` checks the app again before every connection.
DESCRIPTION="the address of a job is given for an app that no longer serves"
FILE="crates/ruum-core/src/apps/jobs/mod.rs"
PERL='s/(if let Err\(refused\) = self\.runtime\.serving_or_why\(&caller\)\.await\?) (\{\s+return no\(Self::why\(refused\)\);\s+\}\s+self\.locate)/$1 \&\& refused == Refusal::OverLimit $2/'
TESTS="-p ruum-runtime-api --test t6_world a_claimed_run_of_a_suspended_or_trashed_app_does_not_start"
PLACEHOLDER=0
