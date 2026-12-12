# Card V-1b mutation: public database reads run as `RoleKind::Read` / `Lens::NoSecret`, showing
# `personal` columns in plain text to anonymous and signed-in outsiders.
# Security rule: `personal` and `secret` columns must ALWAYS return the hidden-value marker on
# public database queries (never plain text and never pseudonyms; design 9.9).
CARD="V-1b"
CASES="query.public_"
DESCRIPTION="public database queries return personal columns in plain text"
FILE="crates/ruum-core/src/databases/query/public.rs"
PERL='s/RoleRef::new\(row\.database_ref\(\), RoleKind::MaskedRead\)/RoleRef::new(row.database_ref(), RoleKind::Read)/; s/lens: postgres_mask::Lens::Public,/lens: postgres_mask::Lens::NoSecret,/'
TESTS="-p ruum-testkit --test privacy privacy_suite"
ENV="RUUM_SUITE_BACKEND=postgres RUUM_REQUIRE_IMPLEMENTED=1 RUUM_DBENGINE_REQUIRE_POSTGRES=1 RUUM_PRIVACY_CASES=query.public_"
PLACEHOLDER=0
