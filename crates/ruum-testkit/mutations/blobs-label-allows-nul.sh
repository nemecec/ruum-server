# check_label does not reject NUL characters in version labels (card FILESAFE2). Rule: labels
# pass check_free_text so NUL returns 422 on both stores.
DESCRIPTION="check_label allows NUL characters in version labels"
FILE="crates/ruum-core/src/blobs/logic.rs"
PERL='s/crate::text::check_free_text\(&l, "label", "\/label", MAX_LABEL_CHARS\)\?;/if l.chars().count() > MAX_LABEL_CHARS { return Err(validation("too long", "shorten")); }/'
TESTS="-p ruum-core --lib blobs::conformance::memory_label_and_content_type_validation -- --exact"
PLACEHOLDER=0
