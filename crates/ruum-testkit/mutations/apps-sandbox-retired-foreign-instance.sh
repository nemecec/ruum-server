# The sweep does not compare the instance with the key of its slot (card LR-4).
DESCRIPTION="a slot that names the instance of another deployment stops it"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/Ok\(st\) if !names_key\(&st, &key, known_app\.unwrap_or\(st\.identity\.app\)\) =>/Ok(st) if false \&\& !names_key(\&st, \&key, known_app.unwrap_or(st.identity.app)) =>/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::the_sweep_leaves_every_other_instance_alone::in_memory -- --exact"
PLACEHOLDER=0
