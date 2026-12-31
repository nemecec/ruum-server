# An agent's publish goes live without a person: the agent branch of publishAppDeployment and
# the refusal of every other principal are skipped (card W-3b). Security rule: design 11.1,
# decision 0006-4: an agent's publish answers 202 with a pending approval and goes live only
# with an approved approval_id. The pattern also removes W-4's secret check inside that branch
# (it comes before the approval); without it the pattern no longer matched and the strict
# nightly reported a SKIP (integration run 23). Since W-3a-m the branch also checks a forced
# rollback across a migration and binds `force` into the approval (integration run 27, the
# strict nightly reported a SKIP again), and since LR-5b it asks for the limit of always-on apps.
DESCRIPTION="an agent publishes without an approval (the agent branch skipped)"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/if ctx\.actor\.is_agent\(\) \{\n\s+if dep\.environment != Environment::Preview && !req\.force \{\n\s+self\.check_rollback_force\(ctx\.tenant, app, &dep\)\.await\?;\n\s+\}\n(?:\s*\/\/[^\n]*\n)*\s+if let Some\(m\) = dep\.manifest\.as_ref\(\) \{\n\s+self\.check_live_secrets\(ctx\.tenant, app, m\)\.await\?;\n\s+\}\n(?:\s*\/\/[^\n]*\n)*\s+self\.check_always_on\(ctx\.tenant, app, dep\.manifest\.as_ref\(\), kind, false\)\n\s+\.await\?;\n\s+let approval = self\n\s+\.request_approval\(ctx, &row, &dep, req\.force, public_url\)\n\s+\.await\?;\n\s+return Ok\(Published::ApprovalRequired\(json!\(\{ "approval": approval \}\)\)\);\n\s+\}\n\s+if !ctx\.actor\.is_user\(\) \{\n\s+return Err\(Error::user_required\(\)\);\n\s+\}\n//'
TESTS="-p ruum-core --lib apps::approvals::tests::an_approved_publish_goes_live_once_as_the_agent -- --exact"
PLACEHOLDER=0
