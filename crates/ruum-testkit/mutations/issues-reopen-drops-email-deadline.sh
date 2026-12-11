# A reopen whose raw copy is gone clears the reporter e-mail's deletion date (backlog T-200,
# card G-4). Security rule: decision 0006-19, review R13: the reporter's e-mail goes 30 days
# after close; a reopen stops that only while the hold can still apply.
DESCRIPTION="a reopen without a raw copy keeps the reporter e-mail for ever"
FILE="crates/ruum-core/src/issues/memory.rs"
PERL='s/                    if hold_until\.is_some\(\) \{\n                        r\.reporter_email_delete_at = None;/                    if true {\n                        r.reporter_email_delete_at = None;/'
TESTS="-p ruum-core --lib issues::tests::a_reopen_without_a_raw_copy_keeps_the_email_deletion_date -- --exact"
PLACEHOLDER=0
