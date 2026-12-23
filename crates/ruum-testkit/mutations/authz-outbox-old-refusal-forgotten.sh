# A failed row of the previous release counts as never tried (Kimi, TREE1-TRIED-UPGRADE-1). Security rule:
# after the upgrade its late try does not bring back a right that a later row revoked.
DESCRIPTION="a refused row of the previous release brings a right back"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/coalesce\(last_error, .{2}\) not like .away: %./coalesce(last_error, \x27\x27) like \x27refused: %\x27/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_refused_row_of_the_previous_release_brings_nothing_back -- --exact"
PLACEHOLDER=0
