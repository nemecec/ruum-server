# The process that follows a run's log renews its workload token without redacting it first
# (card RT-TOKEN, review required change 1). Security rule: the server's own log redaction knows
# a renewed token before the answer can carry it, so a line that holds the token past the
# sandbox supervisor never reaches a reader of the logs.
DESCRIPTION="the follower renews a token without redacting it first"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/            self\.learn_tokens\(l, \[new\.as_str\(\)\]\);\n//'
TESTS="-p ruum-runtime --test kube a_renewed_token_is_redacted_in_the_followed_log"
PLACEHOLDER=0
