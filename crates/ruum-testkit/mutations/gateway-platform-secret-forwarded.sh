# The gateway forwards an Authorization with a platform secret (an agent key, an app password and
# so on) to the code of a public app (card GW-2, T-5 finding S-2). Security rule:
# gateway.openapi.yaml "The check of every request" 3: a platform credential never reaches an app.
DESCRIPTION="a platform secret in Authorization reaches a public app"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/if let Some\(kind\) = refused_secret\(headers\) \{/if let Some(kind) = refused_secret(headers).filter(|_| false) {/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
