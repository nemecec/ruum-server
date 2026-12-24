# A request that is cancelled while its errors are routed is not charged (card TELE-KEEP).
# Rule: a sender with a short timeout gets no issues for free.
DESCRIPTION="a telemetry batch that is cancelled during the routing is not charged"
FILE="crates/ruum-core/src/telemetry/mod.rs"
PERL='s/let charge = ChargeUnlessRefused\(Some\(charge\)\);(.*?)drop\(charge\);/let mut late = ChargeUnlessRefused(None);${1}late.0 = Some(charge);\n                        drop(late);/s; s/charge\.refuse\(\);/late.refuse();/'
TESTS="-p ruum-core --lib issues::tests::monitoring::a_batch_cancelled_while_it_is_routed_is_charged -- --exact"
PLACEHOLDER=0
