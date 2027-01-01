# Rule: a stop of the server waits for a WebDAV change that goes on without its request.
DESCRIPTION="the stop does not wait for a WebDAV change without its request"
FILE="crates/ruum-webdav/src/ops.rs"
PERL='s/let _change = change;/drop(change);/'
TESTS="-p ruum-webdav --lib ops::tests::a_stop_waits_for_a_change_without_its_request -- --exact"
PLACEHOLDER=0
