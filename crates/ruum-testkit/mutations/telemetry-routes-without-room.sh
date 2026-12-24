# The errors of a batch are routed before the meter has room for the charge (card TELE-KEEP).
# Rule: a batch that the meter refuses leaves no issue behind.
DESCRIPTION="a batch that the meter refuses still files issues"
FILE="crates/ruum-core/src/telemetry/mod.rs"
PERL='s/let charge = self\.usage\.hold\(event\)\.await\?;(.*?)charge\.commit\(\);/${1}self.usage.hold(event).await?.commit();/s'
TESTS="-p ruum-core --lib issues::tests::monitoring::a_full_meter_leaves_no_issue_behind -- --exact"
PLACEHOLDER=0
