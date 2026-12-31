# check_content_type accepts arbitrary content_type values without length or ASCII checks (card
# FILESAFE2). Rule: content_type is bounded to 255 printable ASCII bytes.
DESCRIPTION="check_content_type skips length and printable ASCII validation"
FILE="crates/ruum-core/src/blobs/logic.rs"
PERL='s/if ct\.len\(\) > MAX_CONTENT_TYPE_BYTES \|\| !ct\.bytes\(\)\.all\(\|b\| \(0x20\.\.=0x7E\)\.contains\(&b\)\) \{/if false \&\& (ct.len() > MAX_CONTENT_TYPE_BYTES || !ct.bytes().all(|b| (0x20..=0x7E).contains(\&b))) {/'
TESTS="-p ruum-core --lib blobs::conformance::memory_label_and_content_type_validation -- --exact"
PLACEHOLDER=0
