# Rule: WebDAV DELETE evaluates conditional headers before trashing a node.
DESCRIPTION="WebDAV DELETE skips conditional header evaluation"
FILE="crates/ruum-webdav/src/ops.rs"
PERL='s/(require\(s, ctx, &node, Permission::Manage\)\.await\?;\n\s*)if let Err\(err\) = cond\.evaluate\(s, ctx, path, Some\(&node\)\)\.await/$1if false && let Err(err) = cond.evaluate(s, ctx, path, Some(&node)).await/'
TESTS="-p ruum-webdav --test dav conditional_headers_hold_on_delete_move_and_copy -- --exact"
PLACEHOLDER=0
