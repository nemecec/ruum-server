# Card V-1b mutation (review of V-1b, recommended): the call site of the hidden-column check is
# off, so a public query can filter, join, group or order on a `personal` or `secret` column and
# link records or probe values.
# Security rule: hidden columns are usable only as plain items of the select list on a public
# database (design 9.9).
CARD="V-1b"
CASES="query.public_no_linking"
DESCRIPTION="public database queries may use hidden columns outside the select list"
FILE="crates/ruum-core/src/databases/query/public.rs"
PERL='s/    if uses_hidden \{/    if uses_hidden \&\& false {/'
TESTS="-p ruum-testkit --test privacy privacy_suite"
ENV="RUUM_SUITE_BACKEND=postgres RUUM_REQUIRE_IMPLEMENTED=1 RUUM_DBENGINE_REQUIRE_POSTGRES=1 RUUM_PRIVACY_CASES=query.public_"
PLACEHOLDER=0
