# The Postgres `tls_ask_known` accepts `pending_dns` custom domains before DNS ownership is proven
# (card W-5). Security rule: an unverified pending host must never receive a TLS certificate.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="PgDomainStore::tls_ask_known accepts pending_dns hosts"
FILE="crates/ruum-core/src/apps/domains/postgres.rs"
PERL='s/and d\.state in \(\x27pending_certificate\x27, \x27active\x27\)/and d.state in (\x27pending_dns\x27, \x27pending_certificate\x27, \x27active\x27)/'
TESTS="-p ruum-core --lib apps::domains::conformance::runner::postgres_domain_store_conforms -- --exact"
PLACEHOLDER=0
