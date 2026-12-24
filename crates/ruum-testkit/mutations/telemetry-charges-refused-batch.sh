# Metering runs before monitoring reserve/prepare, so a refused batch is charged
# (card TELE-KEEP, backlog T-202). Security/billing rule: a refused batch is not charged.
DESCRIPTION="refused telemetry batch is charged before routing"
FILE="crates/ruum-core/src/telemetry/mod.rs"
PERL='s/                let reserved = monitor\.reserve\(s, identity, &out\.logs\)\.await\?;\n                let counts = monitor\n                    \.prepare\(s, identity, &mut out\.logs, matcher, pseudonymizer, visitor\)\n                    \.await\?;\n                report\.bytes = bytes as u64;\n                self\.record_usage\(identity, bytes\)\.await\?;/                report.bytes = bytes as u64;\n                self.record_usage(identity, bytes).await?;\n                let reserved = monitor.reserve(s, identity, \&out.logs).await?;\n                let counts = monitor\n                    .prepare(s, identity, \&mut out.logs, matcher, pseudonymizer, visitor)\n                    .await?;/'
TESTS="-p ruum-core --lib issues::tests::monitoring::a_refused_batch_is_not_charged -- --exact"
PLACEHOLDER=0
