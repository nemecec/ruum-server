# A visitor that stops reading keeps its answer and its place after it lost its right (card LR-3).
# Security rule: a removed right ends an open answer within 5 s.
DESCRIPTION="the end of the access does not end a write that waits for the visitor"
FILE="crates/ruum-gateway/src/connections.rs"
PERL='s/if current\.is_cut\(cx\) \{/if current.is_cut(cx) \&\& false {/'
TESTS="-p ruum-gateway --test long_answers_and_close_codes a_lost_right_ends_an_answer_that_nobody_reads"
PLACEHOLDER=0
