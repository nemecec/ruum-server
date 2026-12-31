# The memory store takes a second open request for a field (card PROVSAFE).
DESCRIPTION="a reporter is asked twice for one field"
FILE="crates/ruum-core/src/issues/memory.rs"
PERL='s/check_not_asked\(asked, &req\.fields\)\?;/let _ = asked;/'
TESTS="-p ruum-core --lib issues::tests::a_field_is_asked_once_until_the_answer -- --exact"
PLACEHOLDER=0
