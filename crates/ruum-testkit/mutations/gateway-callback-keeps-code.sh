# A refused callback leaves its code usable (card GATEWAY-3, finding GATEWAY-2). Security rule: a
# code that came to the wrong browser is of no use to anybody.
DESCRIPTION="the code of a refused sign-in callback stays usable"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/spend_code\(gw, site, &code\)\.await;/let _ = spend_code(gw, site, \&code);/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
