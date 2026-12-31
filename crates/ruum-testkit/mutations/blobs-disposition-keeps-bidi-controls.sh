# disposition_header leaves Unicode bidirectional control characters in Content-Disposition (card
# FILESAFE2). Rule: Content-Disposition strips U+202A–U+202E and U+2066–U+2069 from file names.
DESCRIPTION="disposition_header keeps bidirectional control characters in filenames"
FILE="crates/ruum-core/src/blobs/signed.rs"
PERL='s/!c\.is_control\(\) && !crate::text::is_bidi_control\(\*c\)/!c.is_control()/'
TESTS="-p ruum-core --lib blobs::signed::tests::disposition_strips_bidi_and_control_characters -- --exact"
PLACEHOLDER=0
