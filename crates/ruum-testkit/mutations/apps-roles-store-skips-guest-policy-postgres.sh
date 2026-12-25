# The store of the app role grants does not check the guest policy in the transaction of the
# grant (card PEOPLE; integration of run 48). Security rule: while the tenant does not allow
# guests, a guest gets no new access, also when the policy closes after the check of the service.
DESCRIPTION="the Postgres role store gives a guest a role while guests are off"
FILE="crates/ruum-core/src/apps/roles/postgres.rs"
PERL='s/(return Err\(crate::sharing::rules::no_such_user\(\)\),\s*Some\(MemberRole::Guest\)) => \{/$1 if false => {/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_app_role_grant_reads_the_guest_policy_again -- --exact"
PLACEHOLDER=0
