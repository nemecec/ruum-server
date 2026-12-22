# An address has sign-in places per app and not over all apps (card GATEWAY-3, review finding 1).
# Security rule: one client address cannot stop the sign-in of every tenant.
DESCRIPTION="the open sign-in bodies of an address are counted per app"
FILE="crates/ruum-gateway/src/own_bodies.rs"
PERL='s/let key = if kind == Kind::SignIn \{/let key = if false \&\& kind == Kind::SignIn {/'
TESTS="-p ruum-gateway --test own_bodies"
PLACEHOLDER=0
