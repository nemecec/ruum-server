# A full map of report codes or sessions refuses every tenant, even one that could let go its
# own oldest entry (card G-4, review finding 2; Kimi review round 4, finding 1).
# Security rule: decision 0006-19 and tenant isolation: the visitors of one tenant never stop
# the reports of another; a full map lets its oldest entry go.
DESCRIPTION="a full map of report codes refuses everybody"
FILE="crates/ruum-gateway/src/reports/store.rs"
PERL='s/        while self\.entries\.len\(\) >= max\.max\(1\) \{/        if self.entries.len() >= max.max(1) {\n            return false;\n        }\n        while false {/'
TESTS="-p ruum-gateway --lib reports::"
PLACEHOLDER=0
