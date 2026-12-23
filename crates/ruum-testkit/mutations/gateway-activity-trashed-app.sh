# A report keeps an app in the trash awake (card LR-2).
DESCRIPTION="a report counts for an app in the trash"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/ \|\| app_in_trash\(s, q\.tenant_id, q\.app_id\)\.await\? \{/ {/'
TESTS="-p ruum-gateway --test open_activity"
PLACEHOLDER=0
