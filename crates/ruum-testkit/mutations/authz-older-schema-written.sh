# A server start writes its permission schema also over the one of a newer release.
# Security rule: an older release never replaces a newer permission schema: that drops relations,
# and brings back a looser permission (card OPS-9, RELIABILITY-5; design 12.7).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="a server start ignores the recorded number of a newer schema"
FILE="crates/ruum-core/src/authz/schema_version.rs"
PERL='s/recorded\.filter\(\|r\| \*r > version\)/recorded.filter(|_| false)/'
TESTS="-p ruum-core --lib authz::schema_version::tests::an_older_release_never_replaces_a_newer_schema -- --exact"
PLACEHOLDER=0
