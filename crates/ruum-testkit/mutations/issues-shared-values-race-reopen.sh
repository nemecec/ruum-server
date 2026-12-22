# The sweep of the shared values does not read the status again under the lock (card CONSENT-1,
# Kimi review 1). Rule: an issue that is open again keeps the values.
DESCRIPTION="a reopen at the same time loses the shared values"
FILE="crates/ruum-core/src/issues/postgres.rs"
PERL='s/         where i\.status = \x27closed\x27 and i\.closed_at <= \$3 for share of i/         where i.updated_at is not null or i.closed_at <= \$3/'
TESTS="-p ruum-core --lib issues::postgres"
PLACEHOLDER=0
