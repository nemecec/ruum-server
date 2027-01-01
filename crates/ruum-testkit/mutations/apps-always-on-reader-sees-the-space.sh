# A reader without edit gets no facts about the space (card ALWAYSON2).
DESCRIPTION="the status tells every reader about the plan and the other apps"
FILE="crates/ruum-core/src/apps/mod.rs"
PERL='s/always_on_status\(standing, edit\)/always_on_status(standing, true)/'
TESTS="-p ruum-core --lib apps::deployments::tests::node22_pipeline::one_app_of_a_space_goes_live_always_on -- --exact"
PLACEHOLDER=0
