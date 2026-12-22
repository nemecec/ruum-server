# The repair of a release that never went live gives back live grants that had ended before it began
# (card PUBLISH-2), for example at the trash: nobody asked for that access.
DESCRIPTION="the sweeper ignores grants_complete"
FILE="crates/ruum-core/src/apps/deployments/runs.rs"
PERL='s/if live != run\.deployment_id && !run\.grants_complete \{/if false {/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_release_that_was_cut_off_gets_its_live_grants_from_the_sweeper -- --exact"
PLACEHOLDER=0
