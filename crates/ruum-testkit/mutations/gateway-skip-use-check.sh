# The gateway lets a signed-in visitor without `use` reach the app (card G-1a). Security rule:
# gateway.openapi.yaml "The check of every request" 2, docs/STEP3.md "How an app runs" rule 3:
# an app gets only requests that passed `use` (live) or `open_preview` (preview).
# Since PUBROLE-1 a signed-in outsider of a public app passes in its own branch (public_role or
# no role); the mutation lets every signed-in visitor through the member branch.
DESCRIPTION="the gateway skips the use check of a signed-in visitor"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/if info\.allowed \{/if true {/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
