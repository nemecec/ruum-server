# The registry client answers a release's tag from its cache (card APP-HEAL): a server adopts, or
# deletes, the image that another server already deleted instead of the rebuilt one.
DESCRIPTION="the tag of a rebuilt release is read from a cache"
FILE="crates/ruum-runtime/src/images.rs"
PERL='s/self\.manifest\(repo, &tag, Some\(&tag\), true\)/self.manifest(repo, \&tag, Some(\&tag), false)/'
TESTS="-p ruum-runtime --lib images::tests::a_tag_that_came_back_names_its_new_image -- --exact"
PLACEHOLDER=0
