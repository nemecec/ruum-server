# A row that the engine refuses fails the whole pass, so the later rows of the tenant wait for
# ever (card TREE-1, AUTHZ-1). Security rule: a refused row never holds back a revocation.
DESCRIPTION="a refused outbox row holds back the later rows"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/Err\(Error::EngineRefused\(m\)\) => sent\.refusal = Some\(m\),/Err(Error::EngineRefused(m)) => return Err(Error::Internal(m)),/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_late_try_never_brings_back_a_revoked_right -- --exact"
PLACEHOLDER=0
