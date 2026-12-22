# The bodies with sign-in codes have no bound (card GATEWAY-3). Security rule: the bodies that the gateway
# reads for itself stay below the connection cap (card GW-2).
DESCRIPTION="the open bodies of sign-ins are not counted"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/gw\.own_bodies\.admit\(kind, Some\(app\), arrived, req\) else \{\n(\s+)own_bodies::log_refused\(kind\);\n\s+return pages::busy\(site\.look\(\)\);\n\s+\};\n\s+let resp = session::take_code/own_bodies::OwnBodies::default().admit(kind, Some(app), arrived, req) else {\n$1own_bodies::log_refused(kind);\n$1return pages::busy(site.look());\n        };\n        let resp = session::take_code/'
TESTS="-p ruum-gateway --test own_bodies"
PLACEHOLDER=0
