# The gateway does not look into the base64 of Basic for a platform secret (card GW-2, T-5 finding
# S-2). Security rule: as gateway-platform-secret-forwarded; WebDAV app passwords are sent as Basic.
DESCRIPTION="a platform secret as a Basic user or password reaches a public app"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/platform_secret_in\(&lenient_base64\(credentials\)\)/platform_secret_in(credentials)/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
