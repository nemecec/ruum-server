# A cursor of one search is valid in every other search of the same caller.
# Rule: a sealed search cursor is bound to the filters of its search (search/mod.rs, `cursor_op`).
DESCRIPTION="Filters::cursor_op does not name the filters"
FILE="crates/ruum-core/src/search/mod.rs"
PERL='s/hex::encode\(Sha256::digest\(text\)\)/{ let _ = text; hex::encode(Sha256::digest("")) }/'
TESTS="-p ruum-core --lib nodes::conformance::memory_stores_conform"
PLACEHOLDER=0
