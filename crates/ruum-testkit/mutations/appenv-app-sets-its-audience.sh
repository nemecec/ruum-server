# An app's own env or secret may name what only the platform sets (card APP-ENV).
DESCRIPTION="an app chooses which visitor tokens it accepts"
FILE="crates/ruum-core/src/runtime/app_keys.rs"
PERL='s/\n    AUDIENCE_ENV,\n    ENV_ENV,\n\];/\n    ENV_ENV,\n    ENV_ENV,\n];/'
TESTS="-p ruum-runtime --test kube the_kubernetes_driver_passes_the_conformance_suite"
PLACEHOLDER=0
