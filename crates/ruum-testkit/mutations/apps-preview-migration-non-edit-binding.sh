# A binding without role edit (a view binding) gets migrations (card W-2d). Every check of the
# role (the manifest, the resolved binding, the granted row) goes through `allows_migrations`, so
# one mutation breaks all three guards.
DESCRIPTION="a non-edit binding gets migrations"
FILE="crates/ruum-core/src/apps/deployments/preview_migrations.rs"
PERL='s/role == Some\(MIGRATION_ROLE\)/role.is_some()/'
TESTS="-p ruum-core --lib apps::deployments::migrations_tests::migrations_need_a_database_binding_with_role_edit -- --exact"
PLACEHOLDER=0
