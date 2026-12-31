# Rule: `If-Match` and `If` compare entity tags strongly.
DESCRIPTION="a weak entity tag matches in If-Match and If"
FILE="crates/ruum-webdav/src/cond.rs"
PERL='s/!self\.weak && self\.opaque == etag\(node\)/self.opaque == etag(node)/'
TESTS="-p ruum-webdav --test dav conditional_headers_hold_on_delete_move_and_copy -- --exact"
PLACEHOLDER=0
