# Rule: a conditional PUT compares the revision in the step that makes the version.
DESCRIPTION="the commit of a conditional PUT does not compare the revision"
FILE="crates/ruum-webdav/src/file.rs"
PERL='s/seen, self\.hold\.revision\)/seen, None)/'
TESTS="-p ruum-webdav --test dav put_if_match_is_checked_atomically_at_commit -- --exact"
PLACEHOLDER=0
