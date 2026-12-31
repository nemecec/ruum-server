# Rule: WebDAV refuses COPY onto itself and exact-name MOVE onto itself with 403 Forbidden.
DESCRIPTION="WebDAV allows self-MOVE and self-COPY"
FILE="crates/ruum-webdav/src/ops.rs"
PERL='s/if existing\.as_ref\(\)\.is_some_and\(\|n\| n\.id == node\.id\) && \(!is_move \|\| name == node\.name\)/if false && existing.as_ref().is_some_and(|n| n.id == node.id) && (!is_move || name == node.name)/'
TESTS="-p ruum-webdav --test dav self_move_and_self_copy_are_refused -- --exact"
PLACEHOLDER=0
