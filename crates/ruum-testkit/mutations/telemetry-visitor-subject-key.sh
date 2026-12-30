DESCRIPTION="the telemetry limit of a person counts each session on its own"
FILE="crates/ruum-gateway/src/telemetry.rs"
PERL='s/Visitor::User \{ info, \.\. \} => Some\(credential_key\(&info\.sub\)\),/Visitor::User { session, .. } => Some(credential_key(session)),/'
TESTS="-p ruum-gateway --lib telemetry::tests::signed_in_sessions_of_one_person_share_one_visitor_allowance"
