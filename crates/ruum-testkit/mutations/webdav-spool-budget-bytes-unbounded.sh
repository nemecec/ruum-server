# Rule: WebDAV PUT writers reserve bytes against per-tenant and global spool byte limits.
DESCRIPTION="WebDAV Writer::write skips reserving bytes from the spool budget"
FILE="crates/ruum-webdav/src/file.rs"
PERL='s/guard\.reserve\(data\.len\(\) as u64\)/{ let _ = guard; Ok::<(), FsError>(()) }/'
TESTS="-p ruum-webdav --test dav chunked_put_works_and_obeys_spool_limits -- --exact"
PLACEHOLDER=0
