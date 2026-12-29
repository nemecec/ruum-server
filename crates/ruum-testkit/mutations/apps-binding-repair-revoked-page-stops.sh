# The repair of targets without an active binding stops at the first one that fails (card DB-GATE).
DESCRIPTION="a revoked target that fails stops the binding repair"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/answer\.add\(self\.repair_target\(tenant, b\.target_node_id\)\.await\);/answer.fixed += self.repair_target(tenant, b.target_node_id).await?;/'
TESTS="-p ruum-core --lib a_revoked_target_that_fails_does_not_stop_the_repair_of_the_others"
PLACEHOLDER=0
