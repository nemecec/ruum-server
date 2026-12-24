# A sign-in starts with a language that is not ours (card SIGN-IN, backlog ET1-6). Rule: a text
# of the request never reaches the identity provider or the cookie as a language.
DESCRIPTION="a sign-in takes any language tag"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/Some\(tag\) => Some\(PageLanguage::of_tag\(tag\)\.ok_or_else/Some(tag) => Some(PageLanguage::of_tag(tag).or(Some(PageLanguage::En)).ok_or_else/'
TESTS="-p ruum-api --lib routes::auth::sign_in_page"
PLACEHOLDER=0
