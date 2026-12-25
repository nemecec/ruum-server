# A code redeemed during a sign-out makes a session whose end no gateway hears of (card GW-FEED).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="redeem_app_code does not lock the platform session"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/ \\\n\s+for share of s"/"/'
TESTS="-p ruum-core --lib identity::app_sign_in::conformance::postgres_impl::a_code_waits_for_a_sign_out -- --exact"
PLACEHOLDER=0
