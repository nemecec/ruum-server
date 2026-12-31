# A large WebDAV MOVE or COPY over an existing folder asks for its place after the trash.
# Rule: the limit refuses it before the old destination is touched (nodes/large.rs).
DESCRIPTION="The WebDAV overwrite does not take the place before the trash"
FILE="crates/ruum-webdav/src/ops.rs"
PERL='s/if let Some\(work\) = work \{\s*held = Some\(s\.nodes\.admit\(ctx, node\.id, work\)\.await\?\);\s*\}/let _ = (work, \&mut held);/'
TESTS="-p ruum-webdav --test dav a_large_overwrite_without_a_place_changes_nothing"
PLACEHOLDER=0
