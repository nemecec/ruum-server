DESCRIPTION="the raw copy includes a secret field"
FILE="crates/ruum-core/src/telemetry/classify.rs"
PERL='s/FieldClass::Secret => \{\n(\s+)self\.report\.hidden/FieldClass::Secret => {\n$1self.capture_personal(path, value);\n$1self.report.hidden/'
TESTS="-p ruum-core --lib telemetry::tests::privacy_suite_passes_in_memory -- --exact"
PLACEHOLDER=0
