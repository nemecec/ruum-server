# A report may be as large as a screenshot, though it holds only text (card GW-2, Kimi review 4). Security
# rule: the memory for the parsed JSON of all reports at once stays below the gateway's limit.
DESCRIPTION="a report takes 40 times the memory planned for it"
FILE="crates/ruum-gateway/src/own_bodies.rs"
PERL='s/bytes: REPORT_BYTES,/bytes: usize::MAX,/'
TESTS="-p ruum-gateway --test report_memory"
PLACEHOLDER=0
