# A touch that lost against another writer counts as done (card LR-2, independent Kimi review, finding 3).
DESCRIPTION="a touch that is not recorded is a success"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/if inner\.put\(&rec, &rv\)\.await\? \{\n(\s*return Ok\(\(\)\);\n\s*\}\n\s*\/\/ Somebody)/if inner.put(\&rec, \&rv).await.unwrap_or(true) || true {\n$1/'
TESTS="-p ruum-runtime --test kube a_touch_that_is_not_recorded_is_an_error"
PLACEHOLDER=0
