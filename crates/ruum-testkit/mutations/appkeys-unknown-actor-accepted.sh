# The SDK in the gallery app lets in an actor it does not know (card APP-KEYS, backlog S-74).
# Security rule: a new kind of visitor never gets into an app that was not made for it.
DESCRIPTION="the vendored SDK accepts a Ruum-User with an unknown actor by default"
FILE="gallery/internal-tool/app/vendor/ruum-app/dist/src/verify.js"
PERL='s/if \(!this\.allowUnknownActors && !KNOWN_ACTORS\.includes\(actor\)\)/if (false)/'
TESTS="-p ruum-runtime --test app_keys -- --nocapture"
PLACEHOLDER=0
