# A sandbox start that fails is tried again at every request (card SANDBOX-2, Kimi review finding
# 4). Rule: a deployment whose start always fails does not make a storm of pods on the shared
# nodes, whoever asks for it.
DESCRIPTION="a failed sandbox start is tried again at every request"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/matches!\(action, Action::Start\(_\)\) && self\.inner\.start_failed\(&key\)/false \&\& self.inner.start_failed(\&key)/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_start_that_fails_is_not_tried_again_at_every_request -- --exact"
PLACEHOLDER=0
