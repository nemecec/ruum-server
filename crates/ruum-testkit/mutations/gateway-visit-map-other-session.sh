# A report takes the shared raw-copy locators of another session or site of the same browser
# visit (card REPORT-5, backlog T-325; review of G-4, finding 5). Privacy rule: a report attaches
# the records of its own session and site only, also from the shared visit map.
DESCRIPTION="the merged visit map takes another session's records"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/                \.filter\(\|r\| r\.site == site && r\.session == Some\(h\)\)\n/                .filter(|_| { let _ = h; true })\n/'
TESTS="-p ruum-gateway --lib reports::"
PLACEHOLDER=0
