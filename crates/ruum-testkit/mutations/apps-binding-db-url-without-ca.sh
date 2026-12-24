# Card DATA-STG. Security rule: an app checks the certificate of the database pooler against the platform's CA, not against the public ones.
DESCRIPTION="the URL of a database binding names no CA file"
FILE="crates/ruum-core/src/apps/bindings/database.rs"
PERL='s/"&sslrootcert=\{f\}"/"\&sslroot={f}"/'
TESTS="-p ruum-core --lib apps::bindings::database::url_tests::the_url_names_the_ca_file_of_the_sandbox -- --exact"
PLACEHOLDER=0
