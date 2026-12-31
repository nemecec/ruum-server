# A browser record's raw copy is matched by its own record ID, never by timestamp (card APPREAD).
# Rule: visit_records pairs raw-copy locators by record ID so equal-timestamp records never swap.
CARD="APPREAD"
DESCRIPTION="visit record raw copies are matched by timestamp instead of record ID"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/entry\s*\.\s*raw_record_id\s*\.\s*and_then\(\|id\| by_id\.remove\(&id\)\)/{ let id = by_id.values().find(|r| r.time == entry.log.time).map(|r| r.id); id.and_then(|id| by_id.remove(&id)) }/s'
TESTS="-p ruum-core --lib issues::tests::report_origin::raw_copy_is_matched_by_record_id_on_equal_timestamps -- --exact"
PLACEHOLDER=0
