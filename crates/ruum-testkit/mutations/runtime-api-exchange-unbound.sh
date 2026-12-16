# The core's exchange binds the delegated token to no sandbox instance (card G-3d, backlog
# T-273 item 4; review of RT-GATE, note 3). Security rule: a delegated token is bound to the
# instance that exchanged it (claim `ins`), so another replica of the same deployment, which
# never held the user's token, cannot use a copy of it.
DESCRIPTION="the core's exchange binds the delegated token to no instance"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/Some\(p\.instance\.0\)/None/'
TESTS="-p ruum-runtime-api --test t6_world security::the_core_binds_an_exchange_to_the_callers_own_sandbox -- --exact"
PLACEHOLDER=0
