# The usage sink takes any principal as the deployer (card I-8, decision 0006-18). Privacy rule:
# only the app, a user or an agent is charged; a visitor never reaches a meter.
DESCRIPTION="a share link or an app is charged as a deployer"
FILE="crates/ruum-core/src/usage/store.rs"
PERL='s/PrincipalKind::User => Ok\(Payer::User \{ id, on_behalf_of \}\),\n(\s*)PrincipalKind::Agent => Ok\(Payer::Agent \{ id, on_behalf_of \}\),\n\s*other => Err\(Error::Internal\(format!\(\n[^\n]*\n\s*\)\)\),/PrincipalKind::Agent => Ok(Payer::Agent { id, on_behalf_of }),\n$1_ => Ok(Payer::User { id, on_behalf_of }),/'
TESTS="-p ruum-core --lib usage::store_tests::never_records_a_visitor -- --exact"
PLACEHOLDER=0
