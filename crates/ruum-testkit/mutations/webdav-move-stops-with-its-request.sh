# Rule: the steps of a MOVE after the trash run to their end, also when the request ends first.
DESCRIPTION="a WebDAV MOVE that loses its request stops between the trash and the save"
FILE="crates/ruum-webdav/src/ops.rs"
PERL='s/tokio::spawn\(steps\)\s*\.await\s*\.unwrap_or_else\(\|_\| Err\(Error::Internal\("webdav: a change was stopped"\.into\(\)\)\)\)/steps.await/'
TESTS="-p ruum-webdav --test dav a_move_that_loses_its_request_never_leaves_the_source_in_the_trash_alone -- --exact"
PLACEHOLDER=0
