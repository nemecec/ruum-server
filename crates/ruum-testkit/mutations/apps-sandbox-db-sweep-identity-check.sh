# The cross-replica database sweep skips the identity check on runtime status (card LR-4).
# Invariant: an instance of another tenant or deployment is never stopped, even if a slot row
# names its instance ID.
DESCRIPTION="Sandbox DB sweep skips the workload identity check before stopping"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/Ok\(st\) if !names_key\(&st, &key, slot\.app_node_id\) => \{/Ok(st) if false && !names_key(&st, &key, slot.app_node_id) => {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::sweep_never_stops_serving_start_check_or_other_tenant_in_memory -- --exact"
PLACEHOLDER=0
