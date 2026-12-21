# A rebuild whose stored source is gone counts as a failure that may pass (card APP-HEAL): the
# owner is never told, and every later trigger builds nothing again and again.
DESCRIPTION="a lost source is not recognized as source_gone"
FILE="crates/ruum-core/src/apps/image_heal.rs"
PERL='s/Err\(e\) if crate::nodes::rules::is_not_found\(&e\) => \{/Err(e) if false \&\& crate::nodes::rules::is_not_found(\&e) => {/'
TESTS="-p ruum-core --lib apps::deployments::tests::image_tests::heal_tests::a_lost_image_whose_source_is_gone_tells_the_owner_once -- --exact"
PLACEHOLDER=0
