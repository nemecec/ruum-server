# The gateways do not hear when the checks begin to see a change of rights (card GW-FEED).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the outbox adds no row when it applies a change of rights"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/if \(out\.rows > 0 \|\| irregular\)\n/if false \&\& (out.rows > 0 || irregular)\n/'
TESTS="-p ruum-core --lib authz::outbox::tests::an_applied_change_of_rights_tells_the_gateways -- --exact"
PLACEHOLDER=0
