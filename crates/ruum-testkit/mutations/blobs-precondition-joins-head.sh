# A save with If-Match or base_version joins the head version (card FILES-SAFE, FILES-5). Rule: a
# precondition names content that the client saw, so the version ID must not stay when it changes.
DESCRIPTION="a save with a precondition can join the head version"
FILE="crates/ruum-core/src/blobs/logic.rs"
PERL='s/coalesce && expected\.is_none\(\)/coalesce \&\& (expected.is_none() || expected.is_some())/'
TESTS="-p ruum-core --lib blobs::conformance::memory_preconditions_stop_lost_updates -- --exact"
PLACEHOLDER=0
