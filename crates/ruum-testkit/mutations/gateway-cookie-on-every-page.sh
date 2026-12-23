# Every answer of an app sets a cookie (card CONSENT-1; the person's decision 5 of 2026-12-22).
# Rule: no cookie without a use.
DESCRIPTION="a page of an app sets a cookie"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/let old_visit = session::remove_old_visit\(req\.headers\(\)\);/let old_visit = HeaderValue::from_str(&session::set_cookie("__Host-ruum_page", "x", None)).ok();/'
TESTS="-p ruum-gateway --test no_cookie"
PLACEHOLDER=0
