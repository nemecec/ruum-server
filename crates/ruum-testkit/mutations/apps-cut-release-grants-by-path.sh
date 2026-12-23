# The repair of a stopped release resolves the paths of app.yaml again (card PUBLISH-2): another node
# can have the path by now, and nobody gave the app that node.
DESCRIPTION="the repair falls back to paths"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/if names\.is_some_and\(\|m\| m\.keys\(\)\.any\(\|name\| !targets\.contains_key\(name\)\)\) \{/if false {/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_grant_comes_back_on_the_same_node_when_its_path_names_another_one -- --exact"
PLACEHOLDER=0
