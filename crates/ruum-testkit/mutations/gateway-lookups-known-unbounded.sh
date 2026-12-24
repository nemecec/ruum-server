# A value that was valid a short time ago takes no turn (card GATEWAY-LOAD, independent Kimi review,
# finding 1). Security rule: a source with one good session has few questions open while the core or
# the database is slow.
DESCRIPTION="the lookups at once of values that were valid have no bound"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/(let deadline = tokio::time::Instant::now\(\) \+ self\.config\.wait;)/if known {\n            return Ok(lookup);\n        }\n        $1/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
