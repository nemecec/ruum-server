# Decrypted personal values are written into the `issue.reveal_decided` journal event by the
# Postgres store (the production writer; `issues-value-in-reveal-event.sh` covers the memory
# store). Security rule: `issue.reveal_decided` carries field names and choices only, never
# personal values (`contracts/events/issue.reveal_decided.schema.json`, card X-2).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the Postgres issue store writes decrypted personal values into issue.reveal_decided"
FILE="crates/ruum-core/src/issues/postgres.rs"
PERL='s/data: reveal_decided_data\(w\.request_id, &w\.allowed, &w\.refused\),/data: serde_json::json!({ "request_id": w.request_id, "allowed": w.allowed, "refused": w.refused, "values": w.revealed_entries }),/'
TESTS="-p ruum-core --lib issues::postgres::tests::pg_receipt_lookup_reveal_mail_outbox_and_sweep -- --exact"
PLACEHOLDER=0
