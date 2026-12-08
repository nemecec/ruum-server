# Decrypted personal values are written into the `issue.reveal_decided` journal event.
# Security rule: `issue.reveal_decided` carries field names and choices only, never personal
# values (`contracts/events/issue.reveal_decided.schema.json`, card X-2).
DESCRIPTION="issue.reveal_decided carries decrypted personal values in the journal event"
FILE="crates/ruum-core/src/issues/memory.rs"
PERL='s/data: reveal_decided_data\(w\.request_id, &w\.allowed, &w\.refused\),/data: json!({ "request_id": w.request_id, "allowed": w.allowed, "refused": w.refused, "values": w.revealed_entries }),/'
TESTS="-p ruum-core --lib issues::tests::allowed_field_is_decrypted_only_into_the_issue_and_never_in_the_event -- --exact"
PLACEHOLDER=0
