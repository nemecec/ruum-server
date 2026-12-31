# The time limit of the export holds for its first page only (card PROVSAFE).
DESCRIPTION="an export runs without an end"
FILE="crates/ruum-api/src/routes/audit.rs"
PERL='s/tokio::time::timeout_at\(self\.until, read\)/tokio::time::timeout_at(self.until + EXPORT_TIME, read)/'
TESTS="-p ruum-api --lib routes::audit::tests::an_export_ends_in_its_time -- --exact"
PLACEHOLDER=0
