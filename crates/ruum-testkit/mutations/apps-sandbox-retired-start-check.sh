# The sweep keeps only what serves (card LR-4).
DESCRIPTION="the sweep stops a preview whose start is checked"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/&& \(may_run\(&a, &d, now\) \|\|/\&\& (serving(\&a, \&d, now) ||/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::the_sweep_leaves_every_other_instance_alone::in_memory -- --exact"
PLACEHOLDER=0
