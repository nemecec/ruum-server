# Rule: an `Overwrite` that is not `T` or `F` is refused.
DESCRIPTION="WebDAV takes an unknown Overwrite value as T"
FILE="crates/ruum-webdav/src/ops.rs"
PERL='s/(eq_ignore_ascii_case\("f"\) => false,\n\s*Some\(_\) => )return Ok\(status\(StatusCode::BAD_REQUEST\)\),/$1true,/'
TESTS="-p ruum-webdav --test dav unsupported_requests_are_refused_and_change_nothing -- --exact"
PLACEHOLDER=0
