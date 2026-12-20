# The gateway ignores the shared visit map and keeps the traces and raw-copy locators of a visit
# to its own process (card REPORT-5, backlog T-325). Rule: a report attaches the records of its
# visit whichever gateway replica got the visit's telemetry batches.
DESCRIPTION="a gateway keeps its visit map to itself"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/        self\.shared_visits = shared;\n/        let _ = shared;\n/'
TESTS="-p ruum-gateway --test report_visit_map"
PLACEHOLDER=0
