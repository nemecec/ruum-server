# A session that is used lives for ever, also a copied one (card MAIL-1, AUTH-6).
DESCRIPTION="a session has no absolute end"
FILE="crates/ruum-core/src/identity/mod.rs"
PERL='s/\.min\(session_last_day\(created_at\)\)//'
TESTS="-p ruum-core --lib identity::tests::a_session_has_a_last_day -- --exact"
PLACEHOLDER=0
