# The budget of held call bodies counts their length and not their memory (card GW-2, T-5 finding
# S-7). Rule: the memory of the bodies stays within the budget that the memory limit covers.
DESCRIPTION="held call bodies are counted by length"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/held\.grow\(size\)\?;/held.grow(chunk.len())?;/'
TESTS="-p ruum-runtime-api --lib internal::tests"
PLACEHOLDER=0
