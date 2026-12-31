# Rule: a WebDAV MOVE or COPY onto itself is refused.
DESCRIPTION="WebDAV lets a node move onto itself"
FILE="crates/ruum-webdav/src/ops.rs"
PERL='s/if same \|\| !is_move \{/if false \&\& (same || !is_move) {/'
TESTS="-p ruum-webdav --test dav self_move_and_self_copy_are_refused -- --exact"
PLACEHOLDER=0
