# The sweep does not look again for the deployment before it stops an instance (card PROVSAFE).
DESCRIPTION="the sweep stops a release that was written meanwhile"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/Ok\(Some\(_\)\) \| Err\(_\) => return \(0, false\),/Ok(Some(_)) => {}\n            Err(_) => return (0, false),/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::the_sweep_leaves_a_release_that_was_written_meanwhile::in_memory -- --exact"
PLACEHOLDER=0
