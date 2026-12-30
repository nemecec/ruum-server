# The sweep only reads slots with an instance, not a crashed start (card LR-4).
DESCRIPTION="an instance whose start crashed runs on after its deployment is replaced"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/if s\.pending \{\s*self\.end_abandoned\(&key, id, s\.app_node_id\)\.await;/if s.pending {/s'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_crashed_start_of_a_retired_version_ends::in_memory -- --exact"
PLACEHOLDER=0
