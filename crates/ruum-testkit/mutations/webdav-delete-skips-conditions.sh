# Rule: the conditions of a WebDAV DELETE hold.
DESCRIPTION="WebDAV DELETE ignores its conditions"
FILE="crates/ruum-webdav/src/ops.rs"
PERL='s/if cond\.check\(target, None\)\.is_none\(\)/if cond.check(target, None).is_none() \&\& false/'
TESTS="-p ruum-webdav --test dav conditional_headers_hold_on_delete_move_and_copy -- --exact"
PLACEHOLDER=0
