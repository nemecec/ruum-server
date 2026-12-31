# validate_name accepts Unicode bidirectional direction controls in new node names (card
# FILESAFE2). Rule: new node names refuse U+202A–U+202E and U+2066–U+2069 with a hint.
DESCRIPTION="validate_name allows bidirectional control characters in new names"
FILE="crates/ruum-core/src/nodes/mod.rs"
PERL='s/if nfc\.chars\(\)\.any\(crate::text::is_bidi_control\) \{/if false \&\& nfc.chars().any(crate::text::is_bidi_control) {/'
TESTS="-p ruum-core --lib nodes::conformance::memory_bidi_name_rule -- --exact"
PLACEHOLDER=0
