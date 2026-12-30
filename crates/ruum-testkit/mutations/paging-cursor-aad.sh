# Sealed cursors drop their `(op, tenant, actor)` associated data binding.
# Security rule: a sealed list cursor is bound to its operation, tenant, and caller so another
# principal or operation cannot open it (`paging::cursor_aad`).
DESCRIPTION="paging::cursor_aad omits operation, tenant, and caller binding"
FILE="crates/ruum-core/src/paging.rs"
PERL='s/pub fn cursor_aad\(op: &str, ctx: &Context\) -> String \{\s*format!\(\s*"\{op\}:\{\}:\{:\?\}:\{\}",\s*ctx\.tenant\.0\.simple\(\),\s*ctx\.actor\.actor\.kind,\s*ctx\.actor\.actor\.id\.0\.simple\(\)\s*\)\s*\}/pub fn cursor_aad(_op: &str, _ctx: &Context) -> String { String::new() }/'
TESTS="-p ruum-core --lib nodes::conformance::memory_stores_conform"
PLACEHOLDER=0
