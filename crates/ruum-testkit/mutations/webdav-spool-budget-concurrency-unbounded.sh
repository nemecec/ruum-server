# Rule: WebDAV enforces a per-tenant limit on concurrent spooled writes.
DESCRIPTION="WebDAV SpoolBudget::acquire skips the per-tenant concurrency check"
FILE="crates/ruum-webdav/src/file.rs"
PERL='s/t\.in_flight >= self\.limits\.max_tenant_concurrent/{ let _ = t; false }/'
TESTS="-p ruum-webdav --test dav chunked_put_works_and_obeys_spool_limits -- --exact"
PLACEHOLDER=0
