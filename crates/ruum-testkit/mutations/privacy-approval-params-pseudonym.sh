# An approval stores and returns each parameter as it was sent.
# Security rule: An approval parameter is a hidden marker, never a value or a pseudonym (decision 0004-24).
# The privacy suite (card T-2) on the Postgres backend; moved up from mutations/planned with card
# A-2W, which wires the statement path of queryDatabase and removes WAIT_A2W.
CARD="A-2W"
CASES="poracle.approval_param,approval.params_hidden"
DESCRIPTION="an approval stores and shows each parameter as it was sent"
FILE="crates/ruum-core/src/databases/access/approvals/mod.rs"
PERL='s/params: QueryLogEntry::hide_params\(params\),/params: params.to_vec(),/; s/"params": QueryLogEntry::hide_params\(&self\.params\),/"params": self.params,/'
TESTS="-p ruum-testkit --test privacy privacy_suite"
ENV="RUUM_SUITE_BACKEND=postgres RUUM_REQUIRE_IMPLEMENTED=1 RUUM_DBENGINE_REQUIRE_POSTGRES=1 RUUM_PRIVACY_CASES=poracle.approval_param,approval.params_hidden"
PLACEHOLDER=0
