DESCRIPTION="the core calls a token of the runtime the app's own"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/\.is_some_and\(\|w\| w\.signed_by_workload_key\(&r\.token\)\)/.is_some_and(|_| false)/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::tokens_of_the_runtime_are_the_platforms_own"
