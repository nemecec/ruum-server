DESCRIPTION="an app in the trash takes sign-ins"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/if crate::internal::gateway::app_in_trash\(state, tenant, node\)\.await\? \{/if false {/'
TESTS="-p ruum-api --lib routes::auth::tests::app_login_refuses_trashed_apps"
