# A claimed run starts although its deployment was replaced, or its app is in the trash or
# suspended (card R-5).
DESCRIPTION="the start of a job does not end at a replaced deployment"
FILE="crates/ruum-core/src/apps/jobs/mod.rs"
PERL='s/let Some\(\(_, dep\)\) = self\.runtime\.serving\(&caller\)\.await\? else/let _ = caller; let Some(dep) = self.s.apps.store().get_deployment(r.tenant_id, r.app_id, open.deployment).await? else/'
TESTS="-p ruum-runtime-api --test t6_world only_the_live_deployment_runs_jobs"
PLACEHOLDER=0
