# Card V-1b mutation (final Kimi review of V-1b): the 63-byte name limit of the public query path
# is off. Postgres cuts longer names to 63 bytes, so a longer alias can name a hidden column that
# the checks, which compare whole names, do not see.
# Security rule: a public database query on Postgres names nothing longer than 63 bytes
# (design 9.9).
CARD="V-1b"
CASES="query.public_no_linking"
DESCRIPTION="public database queries may hold names longer than 63 bytes"
FILE="crates/ruum-core/src/databases/query/rules.rs"
PERL='s/if engine == EngineKind::Postgres && identifier_bytes\(w\) > PG_MAX_IDENTIFIER_BYTES \{/if false \&\& identifier_bytes(w) > PG_MAX_IDENTIFIER_BYTES {/'
TESTS="-p ruum-testkit --test privacy privacy_suite"
ENV="RUUM_SUITE_BACKEND=postgres RUUM_REQUIRE_IMPLEMENTED=1 RUUM_DBENGINE_REQUIRE_POSTGRES=1 RUUM_PRIVACY_CASES=query.public_"
PLACEHOLDER=0
