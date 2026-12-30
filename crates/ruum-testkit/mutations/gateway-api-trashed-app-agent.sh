DESCRIPTION="an agent opens a preview of an app in the trash"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/if allowed && app_in_trash\(s, b\.tenant_id, b\.app_id\)\.await\? \{/if false {/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::trashed_app_is_refused_by_deployment_upstream_and_agent"
