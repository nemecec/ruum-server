# Partner API key accepted on a preview host (card B-3a). Security rule: docs/STEP3.md "Partner
# API keys": partner keys work on live hosts only, never on previews.
DESCRIPTION="partner key accepted on a preview"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/(Partner keys work on live apps-domain hosts only[^\n]*\n[^\n]*\n\s*)if site\.info\.environment != AppEnv::Live \{/${1}if false {/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
