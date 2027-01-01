DESCRIPTION="an automatic rollback keeps an API binding although the person who gave it may not give it any more"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/\.giver_may_still_grant_api\(app_ctx\.tenant, a, spec\)\s*\.await\?/.giver_may_still_grant_api(app_ctx.tenant, a, spec)\n                    .await.map(|_| true)?/'
TESTS="-p ruum-core --lib apps::bindings::tests::an_automatic_rollback_checks_an_api_binding_as_the_person_who_gave_it -- --exact"
PLACEHOLDER=0
