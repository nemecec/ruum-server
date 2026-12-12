# A reporter who cannot see the issue gets its id and no receipt token (card G-4, review
# finding 4). Rule: gateway.openapi.yaml AppReportReceipt "Shown only to reporters who can see
# the issue in Ruum"; everybody else gets a receipt token.
DESCRIPTION="a reporter who cannot see the issue gets no receipt token"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/        Err\(Error::Api\(_\)\) => Ok\(false\),/        Err(Error::Api(_)) => Ok(true),/'
TESTS="-p ruum-core --lib issues::tests::report_origin"
PLACEHOLDER=0
