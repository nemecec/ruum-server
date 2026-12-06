# The source of a new issue is taken from the request body.
# Security rule: `source` is `person` for a user and `agent` for an agent, never a value of the
# body; `monitoring` and `report` issues come only from the platform with the app as actor
# (card X-1, openapi.yaml createIssue).
DESCRIPTION="createIssue takes a user's source from the body"
FILE="crates/ruum-core/src/issues/service.rs"
PERL='s/PrincipalKind::User => IssueSource::Person,/PrincipalKind::User => req.source.as_ref().and_then(|v| v.as_str()).and_then(IssueSource::parse).unwrap_or(IssueSource::Person),/'
TESTS="-p ruum-core --lib issues::tests::the_source_comes_from_the_caller_never_from_the_body -- --exact"
PLACEHOLDER=0
