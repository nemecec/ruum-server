# A report of an open connection starts or wakes the app (card LR-2).
DESCRIPTION="a report of an open connection starts an app"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/(pub async fn active\(&self, q: &UpstreamQuery\) -> Result<bool> \{)/$1\n        self.upstream(q).await?;/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_active_connection_keeps_its_app_awake_in_memory -- --exact"
PLACEHOLDER=0
