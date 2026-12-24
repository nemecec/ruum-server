# A report handoff that the app's bucket refuses still counts in the visitor's bucket, or the
# buckets are not checked (card G-4, review finding 2). Security rule: decision 0006-19; a
# refused request counts nowhere, so a flood cannot spend other buckets.
DESCRIPTION="a refused report request still counts"
FILE="crates/ruum-gateway/src/reports/store.rs"
PERL='s/        if !all_room \{\n            return AdmitOutcome::Refused\(full_bucket\);\n        \}/        let _ = (all_room, full_bucket);/'
TESTS="-p ruum-gateway --lib reports::"
PLACEHOLDER=0
