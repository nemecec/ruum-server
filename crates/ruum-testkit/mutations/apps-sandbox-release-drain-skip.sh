# The sandbox sweep skips the 60 s release drain wait (card LR-4, critic finding 2).
# Invariant: after a publish or manual rollback, the old instance must not stop before the new
# one is healthy or 60 s have passed, so existing calls keep running during drain.
DESCRIPTION="Sandbox sweep skips the release drain wait for superseded live deployments"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/time::Duration::try_from\(self\.release_drain\)\.unwrap_or\(time::Duration::ZERO\)/time::Duration::ZERO/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_release_drains_and_stops_the_old_instance_in_memory -- --exact"
PLACEHOLDER=0
