# The moved-page lookup answers for an address that an app holds now (card ADDR-1). Security rule:
# docs/STEP3.md "Host names and slugs": a "moved" page shows only at a former address; an app that
# holds the slug owns its host.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_app_moved_lookup also answers for a slug an app holds"
FILE="migrations/0027_app_address_reuse.sql"
PERL='s/and not exists \(select 1 from public\.apps h\n/and true or not exists (select 1 from public.apps h\n/'
TESTS="-p ruum-gateway --test host_lookup_pg"
PLACEHOLDER=0
