# A start does not ask again after it (card TRASHSTOP).
DESCRIPTION="a start that began before the trash goes on"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/if self\.refused_now\(tenant, row\.app_node_id, env\)\.await \{/if false {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::a_start_during_the_trash_stops_itself::in_memory -- --exact"
PLACEHOLDER=0
