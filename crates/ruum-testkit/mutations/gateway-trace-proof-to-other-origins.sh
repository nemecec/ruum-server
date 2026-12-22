# The proof of a trace goes to a page of another origin too (card CONSENT-1, Kimi review 1).
DESCRIPTION="another origin can get the proof of a trace"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/        && asked\n//'
TESTS="-p ruum-gateway --test no_cookie"
PLACEHOLDER=0
