# Adding or removing a sign-in method accepts any live session regardless of age (card A-34).
# Security rule: changing sign-in methods requires a fresh sign-in within 10 minutes
# (design 4.2.1).
DESCRIPTION="identity changes skip fresh sign-in window"
FILE="crates/ruum-core/src/identity/mod.rs"
PERL='s/now - created_at <= time::Duration::minutes\(LINK_SIGN_IN_MINUTES\)/true/'
TESTS="-p ruum-core --lib identity::tests::memory_identity_changes_need_a_fresh_sign_in -- --exact"
PLACEHOLDER=0
