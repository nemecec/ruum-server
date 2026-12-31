# A report keeps the instance of a version that no longer serves awake (card LR-2).
DESCRIPTION="a report counts for a deployment that does not serve"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/let Record::Serves\(row\) = self\.record\(q\)\.await\? else \{(\s*return Ok\(false\);)/let Some(row) = self.inner.store.get_deployment(q.tenant_id, q.app_id, q.deployment_id).await? else {$1/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_active_connection_keeps_its_app_awake_in_memory -- --exact"
PLACEHOLDER=0
