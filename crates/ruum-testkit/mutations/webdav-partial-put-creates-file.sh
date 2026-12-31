# Rule: partial PUT with `Content-Range` is refused with 501 before opening or creating any file.
DESCRIPTION="WebDAV dispatch does not refuse PUT with Content-Range up front"
FILE="crates/ruum-webdav/src/lib.rs"
PERL='s/if method == Method::PUT && req\.headers\(\)\.contains_key\(header::CONTENT_RANGE\)/if false && method == Method::PUT && req.headers().contains_key(header::CONTENT_RANGE)/'
TESTS="-p ruum-webdav --test dav unsupported_requests_are_refused_and_change_nothing -- --exact"
PLACEHOLDER=0
