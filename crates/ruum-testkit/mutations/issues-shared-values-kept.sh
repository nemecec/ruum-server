# The values that a reporter shared stay with a closed issue for ever (card CONSENT-1; the person's
# decision 6 of 2026-12-22). Rule: they go 30 days after the issue closed.
DESCRIPTION="the shared values of a report are never deleted"
FILE="crates/ruum-core/src/issues/memory.rs"
PERL='s/if shared && long_closed\.contains\(&\(\*tenant, \*issue\)\) \{/if false \&\& shared \&\& long_closed.contains(\&(*tenant, *issue)) {/'
TESTS="-p ruum-core --lib issues::"
PLACEHOLDER=0
