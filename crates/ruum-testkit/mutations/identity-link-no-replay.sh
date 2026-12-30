# The link-mode callback ignores the result of spending the single-use server-side flow row
# (card A-34).
# Security rule: a link callback must work at most once, even across replicas or when the same
# code and cookie are replayed (design 4.2.1).
DESCRIPTION="link callback allows replaying a spent flow"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/if !spent \{/if false {/'
TESTS="-p ruum-api --lib routes::auth::tests::identity_link_blocks_other_session_replay_and_ended_session -- --exact"
PLACEHOLDER=0
