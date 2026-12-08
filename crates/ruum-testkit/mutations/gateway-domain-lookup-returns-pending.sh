# The custom-domain lookup returns a pending host (card W-5). Security rule:
# docs/STEP3.md "System lookups" and card W-5: only verified `active` custom domains are served;
# `pending_dns` and `pending_certificate` rows must never be returned by `ruum_app_domain_lookup`.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_app_domain_lookup returns pending_dns and pending_certificate hosts"
FILE="migrations/0031_app_custom_domains.sql"
PERL='s/and d\.state = \x27active\x27;/and d.state in (\x27active\x27, \x27pending_dns\x27, \x27pending_certificate\x27);/'
TESTS="-p ruum-gateway --test host_lookup_pg"
PLACEHOLDER=0
