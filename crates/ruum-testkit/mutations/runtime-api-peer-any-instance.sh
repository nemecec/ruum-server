# The core's peer check admits a delegated token from another instance of the same deployment
# (card RT-GATE; Kimi re-check of RT-GATE, finding 1). Security rule: a delegated token is bound
# to the sandbox instance that exchanged it (claim `ins`); another replica, which never held the
# user's token, cannot use a copy of it.
DESCRIPTION="the core's peer check ignores the instance a delegated token is bound to"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/if bound\.is_some_and\(\|b\| b != p\.instance\.0\) \{/if false {/'
TESTS="-p ruum-runtime-api --test t6_world"
PLACEHOLDER=0
