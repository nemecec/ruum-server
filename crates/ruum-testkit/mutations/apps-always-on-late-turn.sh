# A start that waited for its turn asks everything again (card LR-5a).
DESCRIPTION="a start that waited asks nothing again"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/if !self\.still_chosen\(app\)\.await\?/if false/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::an_app_is_asked_again_when_its_turn_comes -- --exact"
PLACEHOLDER=0
