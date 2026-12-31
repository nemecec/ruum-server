# A refusal does not end what was known (card TRASHSTOP).
DESCRIPTION="an app in the trash serves again at a fault of the store"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/self\.inner\.know\(&key, None\);//'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::a_running_app_outlives_a_blink_of_the_memory_store -- --exact"
PLACEHOLDER=0
