# The address of an identity changes and nobody is told (card MAIL-1, AUTH-1; design 4.2.1).
DESCRIPTION="a changed address gives no notice"
FILE="crates/ruum-core/src/identity/mod.rs"
PERL='s/!stored\.is_some_and\(\|s\| s\.eq_ignore_ascii_case\(email\)\)/{ let _ = (stored, email); false }/'
TESTS="-p ruum-core --lib identity::tests::memory_impl::a_linked_identity_is_audited_and_noticed -- --exact"
PLACEHOLDER=0
