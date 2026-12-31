# The manifest may name a folder inside the one it copies (card PROVSAFE).
DESCRIPTION="a broken template passes its check"
FILE="crates/ruum-core/src/templates/manifest.rs"
PERL='s/&& below\(path, from\)/\&\& below(path, from) \&\& path.is_empty()/'
TESTS="-p ruum-core --lib templates::manifest::tests::a_folder_is_not_copied_into_itself -- --exact"
PLACEHOLDER=0
