# The repair of a release that was cut off gives an agent its live grants (card PUBLISH-2).
# Security rule: the rights of an agent end with its request and its scope (decision 0006-3); the
# platform must not grant in its name later.
DESCRIPTION="the sweeper grants in the name of an agent"
FILE="crates/ruum-core/src/apps/deployments/runs.rs"
PERL='s/if !run\.actor\.is_user\(\) \{/if false {/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_release_that_was_cut_off_gets_its_live_grants_from_the_sweeper -- --exact"
PLACEHOLDER=0
