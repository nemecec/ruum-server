# The 5 unhealthy minutes begin again after a sleep (card LR-5a, review).
DESCRIPTION="an instance that was unhealthy before it slept is replaced as soon as it is unhealthy again"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/self\.with\(app, \|m\| m\.unhealthy = None\);//'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::an_unhealthy_instance_that_slept_gets_its_whole_time_again -- --exact"
PLACEHOLDER=0
