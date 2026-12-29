# A publish cuts an open HTTP download instead of letting it drain until the old instance stops
# (card LR-3, design 9.11).
DESCRIPTION="a publish cuts an open HTTP answer"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/crate::Access::Allowed \| crate::Access::Replaced => \{/crate::Access::Allowed => {/; s/crate::Access::Denied \| crate::Access::Unavailable => \{/crate::Access::Replaced | crate::Access::Denied | crate::Access::Unavailable => {/'
TESTS="-p ruum-gateway --test long_answers_and_close_codes"
PLACEHOLDER=0
