# The errors of a batch are routed before the meter has room for the charge (card TELE-KEEP).
# Rule: a batch that the meter refuses leaves no issue behind.
DESCRIPTION="a batch that the meter refuses still files issues"
FILE="crates/ruum-core/src/telemetry/mod.rs"
PERL='s/let charge = self\.usage\.hold\(event\)\.await\?;/let charge = self.usage.hold(event).await;/; s/let charge = ChargeUnlessRefused\(Some\(charge\)\);(.*?)drop\(charge\);/let mut late = ChargeUnlessRefused(None);${1}late.0 = Some(charge?);\n                        drop(late);/s; s/charge\.refuse\(\);/late.refuse();/; s/None => \{\n                charge\.commit\(\);/None => {\n                charge?.commit();/'
TESTS="-p ruum-core --lib issues::tests::monitoring::a_full_meter_leaves_no_issue_behind -- --exact"
PLACEHOLDER=0
