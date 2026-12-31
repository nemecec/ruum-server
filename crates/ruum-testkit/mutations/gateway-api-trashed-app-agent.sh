DESCRIPTION="an agent opens a preview of an app in the trash"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/(gate\s*\.ask\(b\.tenant_id, b\.app_id, Environment::Preview\)\s*\.await\?,\s+Ok\(\(\)\) \| Err\()Refusal::OverLimit\)/$1_)/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::trashed_app_is_refused_by_deployment_upstream_and_agent"
