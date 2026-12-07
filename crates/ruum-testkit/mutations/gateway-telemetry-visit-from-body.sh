# The gateway takes the visit ID from the telemetry request body instead of __Host-ruum_visit
# (card G-2). Security rule: gateway.openapi.yaml /.ruum/v1/telemetry, decision 0006-15: the
# visit comes only from the gateway's cookie, never from the body.
DESCRIPTION="the gateway takes the visit from the body"
FILE="crates/ruum-gateway/src/telemetry.rs"
PERL='s/let visit = session::visit_id\(&visit_cookie\);/let mut visit = session::visit_id(&visit_cookie);/ && s/(let Ok\(inbound\) = serde_json::from_slice::<InboundBatch>\(&bytes\) else \{\n\s*return pages::bad_request\(site\.look\(\)\);\n\s*\};)/$1\n    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) && let Some(b) = v.get("visit").and_then(|s| s.as_str()) { visit = b.to_owned(); }/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
