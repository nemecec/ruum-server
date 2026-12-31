# PgContentStore::open_content keeps its Postgres transaction open across require_trashed_read
# (card FILESAFE2). Rule: no database transaction is held open across authorization checks.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres open_content holds its transaction open across require_trashed_read"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/let v = match version_or_head\(&mut tx, ctx\.tenant, &n, version\)\.await \{\n            Ok\(v\) => Ok\(v\),\n            Err\(e \@ Error::Api\(_\)\) => Err\(e\),\n            Err\(e\) => return Err\(e\),\n        \};\n        tx\.commit\(\)\.await\?;\n        self\.require_trashed_read\(ctx, &n\)\.await\?;\n        let v = v\?;\n        let range/self.require_trashed_read(ctx, \&n).await?;\n        let v = version_or_head(\&mut tx, ctx.tenant, \&n, version).await?;\n        tx.commit().await?;\n        let range/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_trashed_reads_do_not_hold_tx_across_authz -- --exact"
PLACEHOLDER=0
