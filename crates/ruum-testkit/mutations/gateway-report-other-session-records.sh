# A report takes the raw-copy locators of another session of the same browser visit (card G-4,
# review finding 5). Security rule: design 9.7 "only records of this visitor".
DESCRIPTION="a report takes the raw-copy records of every session of the visit"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/\.filter\(\|r\| r\.site == site && r\.session == Some\(h\)\)/.filter(|r| r.site == site)/'
TESTS="-p ruum-gateway --lib reports::tests"
PLACEHOLDER=0
