# Who does not see the folder learns that its events fail (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="who does not see the folder learns that its events fail"
FILE="crates/ruum-core/src/apps/events/resend.rs"
PERL='s/(&& row\.paused\n\s*)&& !self\.sees\(ctx, target\)\.await\?/$1\&\& target.0.is_nil()/'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::a_replay_has_the_same_id_and_needs_the_folder -- --exact"
PLACEHOLDER=0
