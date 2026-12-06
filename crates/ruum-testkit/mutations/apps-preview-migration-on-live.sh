# A preview's migrations run on the live database instead of the preview's branch (card W-2d).
# Security rule (decision 30, 0006-5, STEP3 "How an app runs" rule 6): previews never touch live
# data; migrations of a preview run only on its masked (or schema_only) branch.
DESCRIPTION="a preview's migrations run on the live database"
FILE="crates/ruum-core/src/apps/deployments/preview_migrations.rs"
PERL='s/let branch = match db\.row\(ctx\.tenant, row\.target_node_id\)\.await \{\n\s*Ok\(Some\(b\)\)\n\s*if b\.branch_of\.is_some\(\)\n\s*&& matches!\(b\.branch_data, Some\(DataCopy::Masked \| DataCopy::SchemaOnly\)\) =>/let source = db.row(ctx.tenant, row.target_node_id).await.ok().flatten().and_then(|b| b.branch_of).unwrap_or(row.target_node_id); let branch = match db.row(ctx.tenant, source).await { Ok(Some(b)) if true =>/'
TESTS="-p ruum-core --lib apps::deployments::migrations_tests::a_preview_runs_its_migrations_on_its_branch_only -- --exact"
PLACEHOLDER=0
