# Card PRIV-2 (Kimi's re-check): only a whole request line makes the next number a status.
DESCRIPTION="the HTTP version alone counts as a request line"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/rest\.strip_suffix\(b" HTTP\/"\) else \{\s*return false;\s*\};/rest.strip_suffix(b"HTTP\/") else { return false; };\n    if rest.len() < usize::MAX { return true; }/'
TESTS="-p ruum-core --lib telemetry::tests::priv2::encoded_and_national_values_are_found -- --exact"
PLACEHOLDER=0
