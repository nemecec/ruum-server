# Card DATA-STG. Security rule: a typing error in the setting never sends a database password over a connection without TLS (backlog B1D-11).
DESCRIPTION="a wrong RUUM_APP_DB_SSLMODE means prefer"
FILE="crates/ruum-core/src/apps/bindings/database.rs"
PERL='s/"verify-full"\.to_string\(\)/DEFAULT_SSLMODE.to_string()/'
TESTS="-p ruum-core --lib apps::bindings::database::url_tests::a_wrong_sslmode_is_the_strictest_one -- --exact"
PLACEHOLDER=0
