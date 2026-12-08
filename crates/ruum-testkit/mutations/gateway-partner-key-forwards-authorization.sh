# Partner API key Authorization header is forwarded to the app (card B-3a). Security rule:
# decision 0006 G point 2: the gateway removes Authorization when it authenticated with it.
DESCRIPTION="partner key Authorization forwarded to app"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/(visitor: Visitor::Partner \{[\s\S]*?strip_authorization: )true,/$1false,/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
