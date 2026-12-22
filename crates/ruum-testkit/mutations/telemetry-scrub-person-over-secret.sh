# Card PRIV-2 (review T-5, PV-2): a secret that overlaps a person is hidden, never kept as a raw copy.
DESCRIPTION="a person wins over a secret that it overlaps"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/\(Found::Pseudonym, Found::Hidden\) => \{/(Found::Pseudonym, Found::Hidden) => false \&\& {/'
TESTS="-p ruum-core --lib telemetry::tests::priv2::encoded_secrets_are_hidden_and_win -- --exact"
PLACEHOLDER=0
