# The drop of unknown engine databases does not ask whether the tenant is one of this platform
# (card DBCOPY). Rule: only a database that the server is sure about is dropped.
CARD="DBCOPY"
DESCRIPTION="an unknown engine database of an unknown tenant is dropped"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/if tenants\.find\(tenant\)\.await\.is_err\(\) \{/if false \&\& tenants.find(tenant).await.is_err() {/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::unknown_engine_databases_are_reported_and_dropped_only_when_sure -- --exact"
PLACEHOLDER=0
