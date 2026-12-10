# An active custom domain whose re-checks get no DNS answer is never revoked (card W-5, second
# review, T-196): the verifier records only an attempt, also after 3 days without an answered
# check, so a new DNS owner keeps the host served by making the queries fail.
DESCRIPTION="the active re-check never returns ActiveUnanswered"
FILE="crates/ruum-core/src/apps/domains.rs"
PERL='s/if row\.last_checked_at\.is_none_or\(\|t\| t <= answered_before\) \{/if false \&\& row.last_checked_at.is_none_or(|t| t <= answered_before) {/'
TESTS="-p ruum-core --lib apps::domains::tests::a_dns_error_cannot_keep_a_moved_domain_active -- --exact"
PLACEHOLDER=0
