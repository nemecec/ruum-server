# The exchange skips the actor rule (card R-3 / B-3b). Security rule: only `user`, `agent`, and
# `app` (with `delegate` and chain < 3 hops) actors are exchanged; `partner` and `anonymous` are
# always refused (403; decision 0006-10).
DESCRIPTION="exchangeAppUserToken exchanges any actor"
FILE="crates/ruum-runtime-api/src/api.rs"
PERL='s/if user\.actor != "user" && user\.actor != "agent" && user\.actor != "app" \{/if false {/'
TESTS="-p ruum-runtime-api --test t6_world"
PLACEHOLDER=0
