# A trash hook that comes after the restore stops the app (card TRASHSTOP).
DESCRIPTION="a late trash hook stops a restored app"
FILE="crates/ruum-core/src/apps/stops.rs"
PERL='s/if !self\.store\.standing\(tenant, app\)\.await\?\.trashed \{/if false {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::a_late_trash_hook_leaves_a_restored_app_alone::in_memory -- --exact"
PLACEHOLDER=0
