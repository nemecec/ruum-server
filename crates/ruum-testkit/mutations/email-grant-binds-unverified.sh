# The bind takes the user's email also when it is not verified. The rule is in one place for every
# check (`holds_address!`, card PEOPLE); the session check and the bind of a tenant both read it, so
# a mutation of one of them alone changes nothing.
# Security rule: an unverified email never claims an email grant (decision 0003-2 (b)).
DESCRIPTION="an unverified email binds email grants"
FILE="crates/ruum-core/src/identity/mod.rs"
PERL='s/"\.email_verified and ",(.*?)i\.email_verified and /".id is not null and ",$1/s'
TESTS="-p ruum-core --lib tenants::tests::email_grants::unverified_emails_and_closed_tenants_bind_nothing -- --exact"
PLACEHOLDER=0
