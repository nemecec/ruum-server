# The key set for the sandboxes takes a key with a private member (card APP-KEYS). Security rule: a
# set that holds a private key is refused whole, so a wrong file is noticed and never used.
DESCRIPTION="the app-token key set of the sandboxes accepts a key with a private member"
FILE="crates/ruum-core/src/runtime/app_keys.rs"
PERL='s/if k\.get\("d"\)\.is_some\(\) \{/if false {/'
TESTS="-p ruum-core --lib a_set_with_a_private_member_is_refused"
PLACEHOLDER=0
