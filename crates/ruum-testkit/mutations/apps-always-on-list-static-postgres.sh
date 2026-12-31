# A static site has no instance to keep (card LR-5a).
DESCRIPTION="the list of always-on apps has static sites"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/d\.state = \x27live\x27 and d\.manifest->>\x27runtime\x27 <> \x27static\x27 \\\n(\s+)and d\.manifest#>/d.state = \x27live\x27 \\\n$1and d.manifest#>/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
