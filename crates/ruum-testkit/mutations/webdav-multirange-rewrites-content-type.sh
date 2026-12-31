# Rule: multi-range 206 responses keep `multipart/byteranges` with their boundary intact.
DESCRIPTION="WebDAV content_safety rewrites multipart/byteranges on 206 responses"
FILE="crates/ruum-webdav/src/lib.rs"
PERL='s/let keep_byteranges = res\.status\(\) == StatusCode::PARTIAL_CONTENT/let keep_byteranges = false && res.status() == StatusCode::PARTIAL_CONTENT/'
TESTS="-p ruum-webdav --test dav multi_range_get_preserves_multipart_byteranges_content_type -- --exact"
PLACEHOLDER=0
