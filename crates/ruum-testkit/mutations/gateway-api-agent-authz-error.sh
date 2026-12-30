DESCRIPTION="an error of the permission check of an agent is a refusal"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/Err\(ruum_core::Error::Api\(_\)\) => false,\n                Err\(e\) => return Err\(e\),/Err(_) => false,/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::agent_answer_propagates_authz_internal_errors_as_500"
