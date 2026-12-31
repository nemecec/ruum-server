# The time limit does not count for the first page of the export (card PROVSAFE).
DESCRIPTION="a client that reads late gets the export after its end"
FILE="crates/ruum-api/src/routes/audit.rs"
PERL='s/(may take it late\.\s+if )tokio::time::Instant::now\(\) >= self\.until/${1}false/'
TESTS="-p ruum-api --lib routes::audit::"
PLACEHOLDER=0
