# validate_name_of refuses a stored name that a client sends back (card FILESAFE2). Rule: a name that
# exists stays valid for a move, a copy and a rename.
DESCRIPTION="the stored name of a node is checked as a new name"
FILE="crates/ruum-core/src/nodes/mod.rs"
PERL='s/if current == Some\(nfc\.as_str\(\)\) \{/if false \&\& current == Some(nfc.as_str()) {/'
TESTS="-p ruum-core --lib nodes::conformance::memory_bidi_name_rule -- --exact"
PLACEHOLDER=0
