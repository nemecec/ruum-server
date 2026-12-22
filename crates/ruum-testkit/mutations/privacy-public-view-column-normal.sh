# Card PRIV-1 (PV-10). Security rule: a view column computed from a personal column is hidden from the
# public and cannot be filtered, joined or changed, whatever class a person confirmed.
DESCRIPTION="a published view column over a personal column keeps the class normal"
FILE="crates/ruum-core/src/databases/query/public.rs"
PERL='s/classes\.restrict_views\(engine, &views, &allowed_for_views\);/let _ = (\&mut classes, \&views, \&allowed_for_views);/'
TESTS="-p ruum-testkit --test privacy privacy_suite"
ENV="RUUM_SUITE_BACKEND=postgres RUUM_REQUIRE_IMPLEMENTED=1 RUUM_DBENGINE_REQUIRE_POSTGRES=1 RUUM_PRIVACY_CASES=query.public_"
PLACEHOLDER=0
