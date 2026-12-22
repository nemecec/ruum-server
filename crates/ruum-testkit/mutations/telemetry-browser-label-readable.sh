# Card PRIV-2 (review T-5, PV-3): the text of a click or a failed request is a field of its class, whatever script sent it.
DESCRIPTION="the text of a breadcrumb stays free text"
FILE="crates/ruum-core/src/telemetry/browser.rs"
PERL='s/matches!\(kind, "breadcrumb" \| "failed_request"\)/false \&\& !kind.is_empty()/'
TESTS="-p ruum-core --lib telemetry::tests::priv2::labels_and_addresses_are_personal -- --exact"
PLACEHOLDER=0
