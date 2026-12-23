# The trash hook that finds a release running answers 409 (card PUBLISH-2): the delivery worker ends the
# delivery, so a grant that the release writes late survives the trash.
DESCRIPTION="the trash hook fails with an error that is not retried"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/(fn trash_waits_for_a_release\(\) -> Error \{\s*Error::api\(\s*ErrorCode::)Unavailable/$1Conflict/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_trash_hook_that_finds_a_release_running_is_delivered_again -- --exact"
PLACEHOLDER=0
