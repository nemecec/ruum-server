# Rule: WebDAV upload_limits reads tenant usage internally so guests receive the same quota cap.
DESCRIPTION="WebDAV upload_limits uses caller-restricted usage instead of usage_of"
FILE="crates/ruum-webdav/src/file.rs"
PERL='s/s\.tenants\.usage_of\(ctx\.tenant\)\.await/s.tenants.usage(ctx).await/'
TESTS="-p ruum-webdav --lib file::tests::upload_limits_resolves_quota_for_guests -- --exact"
PLACEHOLDER=0
