# A report keeps an app in the trash awake (card LR-2).
DESCRIPTION="a report counts for an app in the trash"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/match self\.inner\.gate\.serves\(&app, &dep\)\.await\? \{/match serving(&app, &dep, crate::now()).then_some(()).ok_or(Refusal::Stopped) {/'
TESTS="-p ruum-gateway --test open_activity"
PLACEHOLDER=0
