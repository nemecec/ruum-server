# createApp gives a former address to an agent's request (card ADDR-1). Rule: the person's
# decision of 2026-12-05, item 1 (docs/STEP3.md "Host names and slugs"): only a person of the space
# chooses to reuse an address; agents get 403 user_required.
DESCRIPTION="an agent may reuse a former app address"
FILE="crates/ruum-core/src/apps/mod.rs"
PERL='s/if crate::actor::require_user_actor\(ctx\)\.is_err\(\) \{/if false \&\& crate::actor::require_user_actor(ctx).is_err() {/'
TESTS="-p ruum-core --lib apps::tests::a_person_reuses_a_former_address_of_the_same_space"
PLACEHOLDER=0
