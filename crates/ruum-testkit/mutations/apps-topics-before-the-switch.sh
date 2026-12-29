# A server makes and publishes a preview with topics before the switch (card EVT-A): during a rolling
# update a server of the release before publishes it, and the approval names no topics.
DESCRIPTION="topics are taken without the switch"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/api\.get\("topics"\)\.is_some\(\) && !features.events/api.get("topics").is_some() \&\& false \&\& !features.events/'
TESTS="-p ruum-core --lib apps::approvals::tests::no_preview_has_topics_before_the_switch -- --exact"
PLACEHOLDER=0
