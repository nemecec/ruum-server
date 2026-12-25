# The version of a tenant template does not name the content (card SMALL-48): a setup runs with a
# template.yaml that the person did not see.
DESCRIPTION="the version of a tenant template names only the version ID"
FILE="crates/ruum-core/src/templates/mod.rs"
PERL='s/format!\("\{id\}\.\{\}", URL_SAFE_NO_PAD\.encode\(content\.0\)\)/format!("{id}.{}", URL_SAFE_NO_PAD.encode([content.0[0] \& 0; 32]))/'
TESTS="-p ruum-testkit --test templates_setup"
PLACEHOLDER=0
