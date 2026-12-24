# A sign-in starts with a language that is not ours (card SIGN-IN, backlog ET1-6). Rule: a text
# of the request never reaches the identity provider or the cookie as a language.
DESCRIPTION="a sign-in takes any language tag"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/Some\("en"\) => Some\(PageLanguage::En\),/Some(t) if t != "et" => Some(PageLanguage::En),/'
TESTS="-p ruum-api --lib routes::auth::sign_in_page"
PLACEHOLDER=0
