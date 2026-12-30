# Rule: whether a person has an address for mail is not told to a caller who may not see the emails
# of grantees (card SHAREADDR).
DESCRIPTION="addGrant tells a guest whether a mail was queued"
FILE="crates/ruum-api/src/routes/sharing.rs"
PERL='s/if sees_emails \{(\s+answer)/if true {$1/'
TESTS="-p ruum-api --lib routes::sharing::tests::a_guest_does_not_learn_whether_a_person_gets_mail -- --exact"
PLACEHOLDER=0
