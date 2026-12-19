# A full map of report codes or sessions lets go another tenant's live entry (the largest
# holder's oldest) instead of the requester's own (card G-4, Kimi review round 4, finding 1).
# Security rule: tenant isolation of the report limits: the visitors of one tenant never
# cancel another tenant's handoff codes or report sessions.
DESCRIPTION="a full map of report codes evicts another tenant's entry"
FILE="crates/ruum-gateway/src/reports/store.rs"
PERL='s/if !self\.evict_oldest_of\(tenant\) \{/if !self.evict_oldest_of(self.per_tenant.iter().max_by_key(|(_, h)| h.count).map_or(tenant, |(t, _)| *t)) {/'
TESTS="-p ruum-gateway --lib reports::"
PLACEHOLDER=0
