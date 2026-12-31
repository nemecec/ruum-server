# An app names its topics like the events of Ruum (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an app names its topics like the events of Ruum"
FILE="crates/ruum-core/src/apps/manifest.rs"
PERL='s/matches!\(name\.as_str\(\), "node" \| "version"\)/name.is_empty()/'
TESTS="-p ruum-core --lib apps::manifest::tests::an_events_api_has_no_name_of_ruums_own_events -- --exact"
PLACEHOLDER=0
