# Rule: WebDAV COPY and MOVE accept only `T` or `F` for Overwrite and refuse invalid values.
DESCRIPTION="WebDAV Overwrite parser treats invalid values as true"
FILE="crates/ruum-webdav/src/ops.rs"
PERL='s/(Some\(s\) if s\.eq_ignore_ascii_case\("f"\) => false,\n\s*)_ => return Ok\(status\(StatusCode::BAD_REQUEST\)\),/$1_ => true,/'
TESTS="-p ruum-webdav --test dav unsupported_requests_are_refused_and_change_nothing -- --exact"
PLACEHOLDER=0
