# The stages of a preview go on although their server lost the lease (card PUBLISH-2): the sweeper of
# another server ends the preview while they still grant access and start code.
DESCRIPTION="a lost lease does not stop the stages"
FILE="crates/ruum-core/src/apps/deployments/stages.rs"
PERL='s/\(\) = lease\.lost\(\) => None/() = std::future::pending() => None/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_lost_lease_stops_the_stages_of_a_preview -- --exact"
PLACEHOLDER=0
