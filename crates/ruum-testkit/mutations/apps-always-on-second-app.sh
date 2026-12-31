# One always-on app per workspace (card LR-5a).
DESCRIPTION="the keeper keeps every always-on app of a workspace"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/if chosen\.len\(\) >= self\.settings\.per_workspace/if false/'
TESTS="-p ruum-core --lib apps::keeper::tests::a_release_does_not_give_the_place_away -- --exact"
PLACEHOLDER=0
