# The app that the store keeps can be on a later page (card ALWAYSON2, review).
DESCRIPTION="the keeper asks again with the first page only"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/if read == PAGE as usize && l\.app_id > after\.1/if false \&\& l.app_id > after.1 \&\& read > 0/'
TESTS="-p ruum-core --lib apps::keeper::tests::the_kept_app_is_found_on_every_page -- --exact"
PLACEHOLDER=0
