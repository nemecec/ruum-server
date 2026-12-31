DESCRIPTION="the core gives the sandbox of an app in the trash"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/match self\.inner\.gate\.serves\(&app, &dep\)\.await\? \{/match serving(&app, &dep, crate::now()).then_some(()).ok_or(Refusal::Stopped) {/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::trashed_app_is_refused_by_deployment_upstream_and_agent"
