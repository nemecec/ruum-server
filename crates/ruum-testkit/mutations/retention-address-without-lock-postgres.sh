# Card ERASE-1 (Kimi review 1). Rule: an address that a new entry names meanwhile is not deleted; the undo
# of a removed grant needs it. Needs DATABASE_URL.
DESCRIPTION="the deletion of old addresses takes one that a write made young again"
FILE="crates/ruum-core/src/retention.rs"
PERL='s/limit \$3 for update\)/limit \$3)/'
TESTS="-p ruum-core --lib retention::tests::an_address_that_a_new_entry_names_stays -- --exact"
PLACEHOLDER=0
