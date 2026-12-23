# An identity is linked to an account and nobody is told (card MAIL-1, AUTH-1; design 4.2.1).
DESCRIPTION="a linked identity gives no notice"
FILE="crates/ruum-core/src/identity/mod.rs"
PERL='s/for address in own\.into_iter\(\)\.chain\(linked\) \{/for address in own.into_iter().chain(linked).take(0) {/'
TESTS="-p ruum-core --lib identity::tests::memory_impl::a_linked_identity_is_audited_and_noticed -- --exact"
PLACEHOLDER=0
