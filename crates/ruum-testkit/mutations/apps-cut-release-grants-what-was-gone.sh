# The repair of a release that never went live gives back live grants that had ended before it began
# (card PUBLISH-2), for example at the trash, or the grants of a later release that has another
# publisher: nobody asked for that access.
DESCRIPTION="the sweeper ignores regrant_live"
FILE="crates/ruum-core/src/apps/deployments/runs.rs"
PERL='s/if live != run\.deployment_id && run\.regrant_live != Some\(live\) \{/if false {/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_release_that_was_cut_off_gets_its_live_grants_from_the_sweeper -- --exact"
PLACEHOLDER=0
