# The binding repair stops at the first target that fails (card DB-GATE).
DESCRIPTION="a target that fails stops the binding repair"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/page\.add\(self\.repair_target\(tenant, \*target\)\.await\);/page.fixed += self.repair_target(tenant, *target).await?;/'
TESTS="-p ruum-core --lib a_target_that_fails_does_not_stop_the_repair_of_the_others"
PLACEHOLDER=0
