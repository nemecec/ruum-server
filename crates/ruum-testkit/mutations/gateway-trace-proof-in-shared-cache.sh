# An answer with the proof of a trace may stay in a shared cache (card CONSENT-1, Kimi review 2).
DESCRIPTION="an answer with a proof is not private"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/    answer\.append\(header::CACHE_CONTROL, HeaderValue::from_static\("private"\)\);\n//'
TESTS="-p ruum-gateway --lib"
PLACEHOLDER=0
