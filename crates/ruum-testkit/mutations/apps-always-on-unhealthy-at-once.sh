# A short bad moment does not replace an instance (card LR-5a).
DESCRIPTION="an unhealthy instance is replaced at once"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/now - since >= self\.settings\.unhealthy_for/true/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::an_app_that_stays_unhealthy_is_replaced -- --exact"
PLACEHOLDER=0
