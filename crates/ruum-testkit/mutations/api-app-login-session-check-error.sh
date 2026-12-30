DESCRIPTION="a failed session check begins a new sign-in for an app"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/(Nobody knows whether the person is signed in: no new sign-in for that\.\n\s*Err\()e(\) => )return Err\(HttpError\(e\)\)/$1_$2None/'
TESTS="-p ruum-api --lib routes::auth::tests::app_login_tells_no_session_from_a_failed_check"
