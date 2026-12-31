# The records of a visit are those of its own traces, by the trace ID of the record and not by any
# text that names it (card APPREAD).
CARD="APPREAD"
DESCRIPTION="a visit read keeps every backend record that the store answers"
FILE="crates/ruum-core/src/telemetry/lgtm.rs"
PERL='s/&& log_trace_id\(r\)\.is_some_and\(\|t\| traces\.contains\(t\)\)/&& log_trace_id(r).is_some_and(|t| traces.contains(t) || !t.is_empty())/'
TESTS="-p ruum-core --lib telemetry::tests::o1b::lgtm_visit_logs_batches_traces_bounds_pages_and_matches_raw_ids -- --exact"
PLACEHOLDER=0
