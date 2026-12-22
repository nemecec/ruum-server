# A repeated rollback to a lost image asks the registry and the store every time (card APP-HEAL).
DESCRIPTION="each repeated rollback to a lost image asks the registry again"
FILE="crates/ruum-core/src/apps/image_heal.rs"
PERL='s/self\.heals\.note\(dep, &answer\);//'
TESTS="-p ruum-core --lib apps::deployments::tests::image_tests::heal_tests::a_repeated_rollback_asks_the_registry_once -- --exact"
PLACEHOLDER=0
