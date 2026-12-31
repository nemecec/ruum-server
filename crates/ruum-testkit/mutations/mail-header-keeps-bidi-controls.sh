# Mail header_text leaves Unicode bidirectional control characters in mail subjects and headers
# (card FILESAFE2). Rule: mail headers strip U+202A–U+202E and U+2066–U+2069.
DESCRIPTION="mail header_text keeps bidirectional control characters"
FILE="crates/ruum-core/src/tenants/mail.rs"
PERL='s/!c\.is_control\(\) && !is_line_break_like\(\*c\) && !crate::text::is_bidi_control\(\*c\)/!c.is_control() \&\& !is_line_break_like(*c)/'
TESTS="-p ruum-core --lib tenants::mail::tests::bidi_controls_are_stripped_from_headers_and_messages -- --exact"
PLACEHOLDER=0
