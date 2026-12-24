# A sweep runs without the lease, so two servers sweep at the same time (card IMAGE-LIFE, backlog
# T-303).
DESCRIPTION="a scheduled sweep ignores claim_sweep_lease"
FILE="crates/ruum-core/src/apps/sweep_lease.rs"
PERL='s/if !store\.claim_sweep_lease\(kind, holder, lease\)\.await\? \{/if !store.claim_sweep_lease(kind, holder, lease).await? \&\& false {/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::two_servers_never_run_image_or_static_sweep_twice -- --exact"
PLACEHOLDER=0
