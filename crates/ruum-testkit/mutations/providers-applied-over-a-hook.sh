# What a provider applied replaces the state that a hook gave (card PROVSAFE).
DESCRIPTION="an apply wakes an item of the trash"
FILE="crates/ruum-core/src/providers/store.rs"
PERL='s/row\.filter\(\|r\| settled\(r\)\)/row.filter(|_| false)/'
TESTS="-p ruum-core --lib providers::store::"
PLACEHOLDER=0
