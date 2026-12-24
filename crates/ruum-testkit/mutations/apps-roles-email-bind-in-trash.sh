# The in-memory bind takes app role grants on an app in the trash (card PEOPLE; Kimi PEOPLE-R2-2).
DESCRIPTION="an in-memory email app role grant on a trashed app binds"
FILE="crates/ruum-core/src/apps/roles/memory.rs"
PERL='s/&& nodes\.is_trashed\(ctx, g\.app_id\)\.await\.unwrap_or\(true\)/&& false/'
TESTS="-p ruum-core --lib apps::roles::tests::memory_grants_in_the_trash_wait_for_the_restore -- --exact"
PLACEHOLDER=0
