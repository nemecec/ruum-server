# A release starts an instance in a space that its usage cap stops (card LR-4).
DESCRIPTION="a release starts an instance in a space over its usage cap"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/if !matches!\(ask\.await, Ok\(Ok\(\(\)\)\)\)/if !matches!(ask.await, Ok(Ok(()) | Err(Refusal::OverLimit)))/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_release_in_a_capped_space_starts_nothing::in_memory -- --exact"
PLACEHOLDER=0
