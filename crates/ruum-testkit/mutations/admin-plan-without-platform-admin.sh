# Anyone with a sign-in sets the plan of any space (card PLAN-ADMIN, backlog T-318). Security
# rule (STEP3 "Plan changes by a platform admin", decision 0006-17): only a platform admin sets a
# plan; everyone else gets the same `403 platform_admin_required`, before the body is read.
DESCRIPTION="setTenantPlan skips the platform admin check"
FILE="crates/ruum-api/src/routes/admin.rs"
PERL='s/admin::require_platform_admin\(&state\.services, &state\.config\.platform_admins, &who\)\.await\?;\n    let tenant = tenant_id\(&tenant\)\?;\n    let req: PlanRequest/admin::PlatformAdmin { user: ruum_core::UserId(who.actor.actor.id.0), identity: admin::AdminIdentity { issuer: String::new(), subject: String::new() }, signed_in_at: ruum_core::now() };\n    let tenant = tenant_id(&tenant)?;\n    let req: PlanRequest/'
TESTS="-p ruum-api --lib routes::admin::tests::a_normal_user_and_a_tenant_owner_get_403 -- --exact"
PLACEHOLDER=0
