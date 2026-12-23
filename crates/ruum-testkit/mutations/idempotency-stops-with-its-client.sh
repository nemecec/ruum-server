# A write with a key ends when its client goes away (card IDEMP-1, WEB-4).
# Rule: a retry after a lost answer gets the answer of the first request and writes nothing twice.
DESCRIPTION="the idempotency layer runs the request in the future of the connection"
FILE="crates/ruum-api/src/auth.rs"
PERL='s/tokio::spawn\(crate::error::detached\(work\)\)\.await;/Ok::<_, tokio::task::JoinError>(crate::error::detached(work).await);/'
TESTS="-p ruum-api --lib auth::tests::a_client_that_goes_away_does_not_give_its_key_up"
PLACEHOLDER=0
