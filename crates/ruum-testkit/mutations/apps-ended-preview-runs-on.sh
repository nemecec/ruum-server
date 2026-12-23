# A stage of a preview begins although the preview ended meanwhile (card PUBLISH-2).
DESCRIPTION="the stages ignore that their preview ended"
FILE="crates/ruum-core/src/apps/deployments/stages.rs"
PERL='s/Ok\(true\) => Ok\(\(\)\),/Ok(_) => Ok(()),/'
TESTS="-p ruum-core --lib apps::bindings::tests::stages_that_go_on_after_the_sweeper_ended_their_preview_leave_nothing -- --exact"
PLACEHOLDER=0
