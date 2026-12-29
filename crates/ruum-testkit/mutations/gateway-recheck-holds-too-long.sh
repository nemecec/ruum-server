# While the core is silent, the last yes holds for much longer than agreed (card LR-3). Security
# rule: a removed right ends within 13 s also then; fail closed.
DESCRIPTION="the last yes of a recheck holds ten times as long"
FILE="crates/ruum-gateway/src/recheck.rs"
PERL='s/mul_f64\(0\.7 \+ 0\.3/mul_f64(7.0 + 3.0/'
TESTS="-p ruum-gateway --lib recheck::"
PLACEHOLDER=0
