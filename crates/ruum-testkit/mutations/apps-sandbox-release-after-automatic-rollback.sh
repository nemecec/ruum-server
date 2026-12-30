# The instance that an automatic rollback replaced drains too (card LR-4).
DESCRIPTION="a broken version runs on after its automatic rollback"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/ \|\| dep\.state != DeploymentState::Superseded \{/ {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_release_hands_over_to_the_new_instance::in_memory -- --exact"
PLACEHOLDER=0
