# A trigger that assigns more than a constant or the time counts as harmless (T-573, card DB-GATE-2).
DESCRIPTION="every assignment in a trigger is a stamp"
FILE="crates/ruum-dbengine/src/postgres/code_sites.rs"
PERL='s/\(VALUES\.contains\(&value\)/(true || VALUES.contains(&value)/'
TESTS="-p ruum-dbengine --lib -- postgres::code_sites::tests::only_a_body_that_reads_nothing_is_harmless"
PLACEHOLDER=0
