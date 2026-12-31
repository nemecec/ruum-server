# Only a plan that allows it keeps an app awake (card LR-5a).
DESCRIPTION="the keeper ignores the plan of the workspace"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/if !\(self\.plan\)\(first\.tenant_id\)\.await\?/if !(self.plan)(first.tenant_id).await? \&\& false/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::an_app_is_asked_again_when_its_turn_comes -- --exact"
PLACEHOLDER=0
