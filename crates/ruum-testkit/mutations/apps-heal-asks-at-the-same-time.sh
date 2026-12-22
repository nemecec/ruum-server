# Releases that ask about one lost image at the same time do not take turns (card APP-HEAL): each
# asks the registry, so a tenant decides how many requests a slow registry gets.
DESCRIPTION="many rollbacks to a lost image at the same time each ask the registry"
FILE="crates/ruum-core/src/apps/image_heal.rs"
PERL='s/let _turn = turn\.lock\(\)\.await;/let _ = \&turn;/'
TESTS="-p ruum-core --lib apps::deployments::tests::image_tests::heal_tests::a_repeated_rollback_asks_the_registry_once -- --exact"
PLACEHOLDER=0
