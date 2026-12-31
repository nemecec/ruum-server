# Rule: strong entity-tag comparison for If-Match and If rejects weak `W/` tags.
DESCRIPTION="WebDAV strong entity-tag comparison accepts weak tags"
FILE="crates/ruum-webdav/src/cond.rs"
PERL='s/fn strong_matches\(&self, current: &str\) -> bool \{\n\s*!self\.weak && self\.opaque == current/fn strong_matches(&self, current: &str) -> bool {\n        self.opaque == current/'
TESTS="-p ruum-webdav --test dav conditional_headers_hold_on_delete_move_and_copy -- --exact"
PLACEHOLDER=0
