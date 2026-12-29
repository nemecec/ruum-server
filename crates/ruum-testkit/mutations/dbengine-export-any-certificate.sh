# pg_dump of an export does not get the CA of the data cluster (DS-4, card DB-GATE-2).
DESCRIPTION="an export does not check the certificate"
FILE="crates/ruum-dbengine/src/postgres/export.rs"
PERL='s/"sslrootcert" \| "ssl-root-cert" \| "ssl-ca" => Some\("PGSSLROOTCERT"\)/"sslrootcert" | "ssl-root-cert" | "ssl-ca" => None/'
TESTS="-p ruum-dbengine --lib -- postgres::export::tests::pg_dump_checks_the_certificate_as_the_platform_does"
PLACEHOLDER=0
