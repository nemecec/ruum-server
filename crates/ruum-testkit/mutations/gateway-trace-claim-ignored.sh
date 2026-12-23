# A page keeps a trace although a page on another replica claimed it first (card CONSENT-1, Kimi's
# independent review, finding 1). Security rule: a report has the server records of its own page only.
DESCRIPTION="a refused claim of a trace counts"
FILE="crates/ruum-gateway/src/visit_store.rs"
PERL='s/for \(\(i, _\), mine\) in asked\.into_iter\(\)\.zip\(answers\) \{/for ((i, _), mine) in asked.into_iter().zip(answers.into_iter().map(|_| true)) {/'
TESTS="-p ruum-gateway --test report_visit_map"
PLACEHOLDER=0
