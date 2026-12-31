# The link-mode callback skips checking that the live session belongs to the user and session
# that started the link flow (card A-34).
# Security rule: an attacker-started link flow (or a flow from another session) must never attach
# an identity to a victim's account (design 4.2.1).
DESCRIPTION="link callback ignores session binding"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/if who\.user\(\) != Some\(target\.user_id\) \|\| who\.session_id != Some\(target\.session_id\) \{/if false {/'
TESTS="-p ruum-api --lib routes::auth::tests::identity_link_blocks_other_session_replay_and_ended_session -- --exact"
PLACEHOLDER=0
