# A version that a release retired still starts (card LR-4).
DESCRIPTION="a start that began before a release runs the old version after it"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/if !self\.still_serves\(row\)\.await/if false && !self.still_serves(row).await/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_version_that_a_release_retired_does_not_start::in_memory -- --exact"
PLACEHOLDER=0
