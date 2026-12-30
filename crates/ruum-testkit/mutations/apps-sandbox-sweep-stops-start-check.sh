# The sandbox sweep checks only `serving` instead of `may_run`, stopping a preview start check
# (card LR-4).
# Invariant: an instance of a deployment that serves or of a start check is never stopped.
DESCRIPTION="Sandbox sweep stops a running preview start check"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/let allowed = same_env && may_run\(&a, &d, now\);/let allowed = same_env && serving(&a, &d, now);/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::sweep_never_stops_serving_start_check_or_other_tenant_in_memory -- --exact"
PLACEHOLDER=0
