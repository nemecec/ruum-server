# The memory store of the shared visit map lets go another tenant's oldest entry when it is full
# (card REPORT-5, backlog T-234). Security rule: both stores keep one rule (the conformance suite).
DESCRIPTION="MemoryVisitStore evicts another tenant's entry from a full map"
FILE="crates/ruum-gateway/src/visit_store.rs"
PERL='s/if !m\.evict_oldest\(\|r\| r\.tenant == e\.tenant\)/if !m.evict_oldest(|_| true)/'
TESTS="-p ruum-gateway --lib visit_store::"
PLACEHOLDER=0
