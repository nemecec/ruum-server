# Rule: an `If` header holds when one of its lists does (RFC 4918, 10.4.3).
DESCRIPTION="a list of an If header that fails refuses the request"
FILE="crates/ruum-webdav/src/cond.rs"
PERL='s/(if !list\.holds\(node\) \{\n\s*)continue;/$1return None;/'
TESTS="-p ruum-webdav --lib cond::tests::if_holds_when_one_list_holds -- --exact"
PLACEHOLDER=0
