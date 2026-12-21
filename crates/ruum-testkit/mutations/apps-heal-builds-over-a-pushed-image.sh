# A rebuild does not adopt the image that a stopped rebuild pushed under the release's tag (card
# APP-HEAL): the push user cannot move the tag, so no later rebuild could ever end.
DESCRIPTION="a rebuild ignores the image a stopped rebuild pushed"
FILE="crates/ruum-core/src/apps/image_heal.rs"
PERL='s/Ok\(Some\(digest\)\) => return self\.adopt\(row, heal, digest\)\.await,/Ok(Some(_)) => {}/'
TESTS="-p ruum-core --lib apps::deployments::tests::image_tests::heal_tests::an_image_a_stopped_rebuild_pushed_is_adopted -- --exact"
PLACEHOLDER=0
