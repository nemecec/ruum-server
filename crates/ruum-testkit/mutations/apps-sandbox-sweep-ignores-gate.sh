# The sweep keeps what the one rule refuses (card TRASHSTOP).
DESCRIPTION="the sweep keeps an app over its cap or in the trash"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/&& !self\.inner\.refused_now\(tenant, app, env\)\.await;/;/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::the_cap_of_the_previews_stops_the_previews_only::in_memory -- --exact"
PLACEHOLDER=0
