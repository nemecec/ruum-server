# The gateway compares the raw path with its own (card GATEWAY-3, finding GATEWAY-8). Security rule: no
# form of a path under /.ruum/ reaches an app.
DESCRIPTION="an encoded path under /.ruum/ reaches the app"
FILE="crates/ruum-gateway/src/paths.rs"
PERL='s/let path = decoded\(path\);/let path = if path.is_empty() { decoded(path) } else { path.as_bytes().to_vec() };/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
