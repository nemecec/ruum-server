# A named diff plugin answers with the cached result of another one (card FILES-SAFE). Rule: a plugin
# that the caller names is the only one that may answer.
DESCRIPTION="the diff cache knows only the first plugin that may answer"
FILE="crates/ruum-core/src/versions/diff.rs"
PERL='s/let key = \(chain, /let key = (chain[..1].to_vec(), /'
TESTS="-p ruum-core --lib blobs::tests::a_cached_fallback_is_not_the_answer_of_a_named_plugin -- --exact"
PLACEHOLDER=0
