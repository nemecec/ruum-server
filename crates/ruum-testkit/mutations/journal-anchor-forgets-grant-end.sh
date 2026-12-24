# Card ERASE-1 (second review). Rule of decision 0002-6: a guest whose grant was removed learns of no
# later trash. The retention keeps the grant from before the trash, so it must keep its end too.
DESCRIPTION="the retention keeps a grant from before a trash and forgets that it was removed"
FILE="crates/ruum-core/src/journal/anchors.rs"
PERL='s/    if !ends \|\| earlier \{/    if !ends || (earlier \&\& false) {/'
TESTS="-p ruum-core --test properties feed::a_grant_removed_in_the_trash_shows_no_later_trash -- --exact"
PLACEHOLDER=0
