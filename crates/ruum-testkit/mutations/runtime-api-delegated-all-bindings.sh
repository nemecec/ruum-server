# The delegated token names every binding, not only those with on_behalf_of_user (card R-3).
# Security rule: delegated-token.schema.json `bindings`: only the bindings that act for the user.
DESCRIPTION="the delegated token names every node binding"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
# Since B-3b the filter also takes API bindings with `delegate`; the mutation drops its
# on_behalf_of_user check (integration run 32: the old pattern no longer matched, SKIP).
PERL='s/\.filter\(\|r\| \{\n(\s*)if !r\.on_behalf_of_user \{\n\s*return false;\n\s*\}\n/.filter(|r| {\n/'
TESTS="-p ruum-runtime-api --test t6_world"
PLACEHOLDER=0
