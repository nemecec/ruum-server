DESCRIPTION="the core gives the sandbox of an app in the trash"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/Ok\(true\) => return Json\(UpstreamAnswer::NotRunning\)\.into_response\(\),/Ok(true) => {}/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::trashed_app_is_refused_by_deployment_upstream_and_agent"
