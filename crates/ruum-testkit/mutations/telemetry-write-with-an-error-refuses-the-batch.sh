# The routing counts an issue as written only when its creation answers without an error (card
# SMALL-49, backlog T-589; Kimi review 1, finding 2). Rule: a creation can be stored although its
# answer is an error; such a batch is stored and charged once.
DESCRIPTION="a batch is refused uncharged although its issue is stored"
FILE="crates/ruum-core/src/issues/errors.rs"
PERL='s/\*wrote = true;\n        let issue = self/let issue = self/; s/(\.file_platform_issue\(.*?\n            \)\n            \.await\?;)/${1}\n        *wrote = true;/s'
TESTS="-p ruum-core --lib issues::tests::monitoring::a_failed_routing_after_a_write_keeps_the_batch_in_memory -- --exact"
PLACEHOLDER=0
