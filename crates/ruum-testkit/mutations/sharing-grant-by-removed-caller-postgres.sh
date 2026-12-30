# The Postgres `addGrant` and `addAppRoleGrant` do not look again whether the caller is in the
# tenant (card PEOPLE; Kimi PEOPLE-R2-1). Security rule: a person whose removal came first gives
# no right, least of all to their own address. Needs DATABASE_URL.
DESCRIPTION="a removed caller still grants in Postgres"
FILE="crates/ruum-core/src/sharing/postgres.rs"
PERL='s/access\.map\(Some\)\.ok_or_else\(\|\| Error::not_found\("tenant"\)\)/Ok(access)/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_a_removed_person_gives_themselves_nothing -- --exact"
PLACEHOLDER=0
