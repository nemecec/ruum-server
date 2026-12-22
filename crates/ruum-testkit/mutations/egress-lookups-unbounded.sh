# One tenant leaves any number of stuck name lookups behind (RUNTIME-6).
DESCRIPTION="the lookups of one tenant are not bounded"
FILE="crates/ruum-egress/src/limits.rs"
PERL='s/let mine = self\.lookups\.clone\(\)\.try_acquire_owned\(\)\.ok\(\)\?;/let mine = all.clone().try_acquire_owned().ok()?;/'
TESTS="-p ruum-egress stuck_lookups"
PLACEHOLDER=0
