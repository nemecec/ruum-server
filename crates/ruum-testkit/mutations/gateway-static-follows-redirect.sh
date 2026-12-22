# The gateway follows redirects of the object store (decision 0008-4; Kimi k14i6, 4). Rule: the
# gateway reads only the object that the core's link names; it follows no redirect elsewhere.
DESCRIPTION="the gateway follows redirects when it fetches a static file link"
FILE="crates/ruum-gateway/src/static_files.rs"
PERL='s/if r\.status\(\) != StatusCode::OK \{/let r = match r.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()?.parse::<http::Uri>().ok()) { Some(to) => { let q = http::Request::get(to).body(Body::empty()).unwrap(); self.objects.request(q).await.unwrap() } None => r };\n        if r.status() != StatusCode::OK {/'
TESTS="-p ruum-gateway --test static_links a_core_without_the_route_and_a_redirect_fail_closed -- --exact"
PLACEHOLDER=0
