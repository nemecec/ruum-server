# The partner key lookup function returns another column (card B-3a). Security rule:
# docs/STEP3.md "System lookups": ruum_partner_key_lookup returns only (tenant_id, key_id).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_partner_key_lookup returns the key name too"
FILE="migrations/0038_partner_key_lookup.sql"
PERL='s/returns table \(tenant_id uuid, key_id uuid\)/returns table (tenant_id uuid, key_id uuid, key_name text)/; s/select k\.tenant_id, k\.id\n/select k.tenant_id, k.id, k.name\n/'
TESTS="-p ruum-gateway --test host_lookup_pg"
PLACEHOLDER=0
