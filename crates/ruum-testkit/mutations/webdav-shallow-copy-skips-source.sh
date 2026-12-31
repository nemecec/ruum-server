# Rule: a COPY with `Depth: 0` and a condition on the source compares it right before the change.
DESCRIPTION="a shallow WebDAV COPY does not compare its source again"
FILE="crates/ruum-webdav/src/ops.rs"
PERL='s/if !same \{/if !same \&\& false {/'
TESTS="-p ruum-webdav --lib ops::tests::a_shallow_copy_compares_its_source_before_the_change -- --exact"
PLACEHOLDER=0
