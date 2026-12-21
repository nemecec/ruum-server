# A rebuild of a lost image begins on the driver's `image_not_found` alone, without the
# registry's own answer (card APP-HEAL): any start error that looks like a lost image (a driver
# without a registry) would make the platform build.
DESCRIPTION="a rebuild begins although the registry holds the image"
FILE="crates/ruum-core/src/apps/image_heal.rs"
PERL='s/Some\(true\) => return Err\(HealAnswer::Present\),/Some(true) => {}/'
TESTS="-p ruum-core --lib apps::deployments::tests::image_tests::heal_tests::only_a_release_whose_image_the_registry_lacks_is_rebuilt -- --exact"
PLACEHOLDER=0
