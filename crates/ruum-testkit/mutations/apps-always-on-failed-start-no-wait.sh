# A start that fails waits longer each time (card LR-5a).
DESCRIPTION="a failed start is tried again in every round"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/m\.not_before = Some\(Instant::now\(\) \+ wait\)/m.not_before = None/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::an_app_that_does_not_stay_up_waits_longer_and_longer -- --exact"
PLACEHOLDER=0
