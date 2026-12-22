# Card PRIV-2 (Kimi re-check, finding 1): a secret in a form encoding inside an address is hidden and never kept as a raw copy.
DESCRIPTION="a secret inside a person of another view is dropped"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/more\.retain\(\|h\| h\.pattern\.found\(\) == Found::Hidden \|\| /more.retain(|h| /'
TESTS="-p ruum-core --lib telemetry::tests::priv2::an_address_with_a_secret_is_never_captured -- --exact"
PLACEHOLDER=0
