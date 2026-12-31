# Rule: conditional WebDAV PUT checks the expected node revision atomically at commit time.
DESCRIPTION="WebDAV Writer::commit drops if_revision on complete_upload_checked"
FILE="crates/ruum-webdav/src/file.rs"
PERL='s/t\.complete_upload_checked\(&self\.ctx, upload\.id, seen, self\.if_revision\)/t.complete_upload_checked(&self.ctx, upload.id, seen, None)/'
TESTS="-p ruum-webdav --test dav put_if_match_is_checked_atomically_at_commit -- --exact"
PLACEHOLDER=0
