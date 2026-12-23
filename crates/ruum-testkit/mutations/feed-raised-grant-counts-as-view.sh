# Card ERASE-1 (Kimi's re-check). Rule of decision 0002-6: who could restore a node in the trash
# learns of its purge, also when the right came with a change of a grant (`new_role`).
DESCRIPTION="a grant that was raised to manage counts as view in the feed"
FILE="crates/ruum-core/src/journal/feed.rs"
PERL='s/let role = e\.data\.get\("new_role"\)\.unwrap_or\(&e\.data\["role"\]\);/let role = \&e.data["role"];/'
TESTS="-p ruum-core --lib journal::feed::tests::a_grant_raised_to_manage_in_the_trash_shows_the_purge -- --exact"
PLACEHOLDER=0
