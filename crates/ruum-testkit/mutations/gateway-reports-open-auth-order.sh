DESCRIPTION="the body of a report press is read before the access check"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/let outcome = check::check\(gw, site, &parts\.headers\)\.await;/let _early = axum::body::to_bytes(body, MAX_OPEN_BODY).await; let body = Body::empty(); let outcome = check::check(gw, site, \&parts.headers).await;/'
TESTS="-p ruum-gateway --lib reports::tests::open_checks_access_before_reading_the_body"
