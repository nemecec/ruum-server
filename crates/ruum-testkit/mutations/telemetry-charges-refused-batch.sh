# A batch is charged before its errors are routed (card TELE-KEEP, T-202).
# Rule: a batch that is refused there is not charged.
DESCRIPTION="a refused telemetry batch is charged"
FILE="crates/ruum-core/src/telemetry/mod.rs"
PERL='s/        let mut routed = match &self\.services \{/        self.usage.record(UsageEvent { tenant: identity.tenant, app: identity.app, deployment: None, charged: Charged::App, meter: Meter::TelemetryBytes, quantity: 1, at: crate::now() }).await?;\n        let mut routed = match \&self.services {/'
TESTS="-p ruum-core --lib issues::tests::monitoring::a_refused_batch_is_not_charged"
PLACEHOLDER=0
