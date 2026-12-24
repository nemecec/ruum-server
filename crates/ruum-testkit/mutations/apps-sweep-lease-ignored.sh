# The scheduled image sweep ignores the platform-wide sweep lease so two replicas sweep twice
# (card IMAGE-LIFE, Rule 4, backlog T-303).
DESCRIPTION="scheduled image sweep ignores claim_sweep_lease"
FILE="crates/ruum-core/src/apps/image_gc.rs"
PERL='s/if !self\n\s*\.deps\n\s*\.store\n\s*\.claim_sweep_lease\(super::store::SweepKind::ImageGc, holder, lease\)\n\s*\.await\?/if false/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::two_servers_never_run_image_or_static_sweep_twice -- --exact"
PLACEHOLDER=0
