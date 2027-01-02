# An action trusts what it found before its locks (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an action trusts what it found before its locks"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/let Picked \{ ids, more \} = match again\.await\? \{/let _ = again.await?;\n        let Picked { ids, more } = match Ok::<_, Acted>(first) {/'
TESTS="-p ruum-core --lib apps::events::conformance::resend::postgres_an_action_looks_again_under_its_locks -- --exact"
PLACEHOLDER=0
