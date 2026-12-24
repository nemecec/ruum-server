# A store that refuses to count old metrics stops the deletion of old logs (card TELE-KEEP).
# Rule: the logs go after the days of the plan, whatever the other stores answer.
DESCRIPTION="a refused count is a failed deletion of logs"
FILE="crates/ruum-core/src/telemetry/retention.rs"
PERL='s/        let logs = self\.sweep_logs\(tenant, plan, now\)\.await;\n/        self.sweep_metrics_and_traces(tenant, plan, now).await?;\n        let logs = self.sweep_logs(tenant, plan, now).await;\n/'
TESTS="-p ruum-core --lib telemetry::retention::"
PLACEHOLDER=0
