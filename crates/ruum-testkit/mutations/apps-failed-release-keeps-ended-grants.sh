# A release that failed after it ended live grants does not give them back and ends its record (card
# PUBLISH-2): the live version stays without its access, and nobody is told.
DESCRIPTION="a failed release forgets the grants that it ended"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/self\.give_back_after_failure\(ctx\.tenant, run\)\.await/Ok::<(), Error>(())/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_failed_release_gives_back_the_live_grants_that_it_ended -- --exact"
PLACEHOLDER=0
