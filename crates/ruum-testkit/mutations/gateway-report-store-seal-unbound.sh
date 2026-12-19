# A sealed report payload opens in a row of another tenant (card GW-SHARED). Security rule:
# tenant isolation of the shared report state: a payload is bound to its kind, key and tenant.
DESCRIPTION="the sealed report payload is not bound to its tenant"
FILE="crates/ruum-gateway/src/reports/store.rs"
PERL='s/format!\("ruum-gateway-report\\0\{\}\\0\{hex\}\\0\{\}", kind\.name\(\), tenant\.0\)/{ let _ = tenant; format!("ruum-gateway-report\\0{}\\0{hex}", kind.name()) }/'
TESTS="-p ruum-gateway --lib reports::store"
PLACEHOLDER=0
