# `AppPermissions.manage_roles` skips `holds_as_caller` (backlog P-133), ignoring whether the
# caller actually holds the active `grants_roles` role within their agent scope.
DESCRIPTION="manage_roles ignores holds_as_caller and agent scope"
FILE="crates/ruum-core/src/apps/roles.rs"
PERL='s/(let Some\(g\) = live\.iter\(\)\.find\(\|r\| r\.grants_roles\) else \{\n\s+return Ok\(false\);\n\s+\};\n\s+)self\.holds_as_caller\(ctx, app, &g\.name\)\.await/${1}Ok(true)/'
TESTS="-p ruum-core --lib apps::roles::tests::manage_roles_in_app_permissions -- --exact"
PLACEHOLDER=0
