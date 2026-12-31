# PgContentStore::complete_upload_since hardcodes Completed instead of returning the real upload
# status under FOR UPDATE (card FILESAFE2). Rule: completion reports the real non-open status.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres complete_upload_since hardcodes UploadStatus::Completed for non-open uploads"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/let status = upload_status_of\(&status, expires_at, crate::now\(\)\);\n        if status != UploadStatus::Open \{\n            return Err\(logic::upload_not_open\(status\)\);/let status = upload_status_of(\&status, expires_at, crate::now());\n        if status != UploadStatus::Open {\n            return Err(logic::upload_not_open(UploadStatus::Completed));/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_complete_upload_reports_true_status_and_expiry -- --exact"
PLACEHOLDER=0
