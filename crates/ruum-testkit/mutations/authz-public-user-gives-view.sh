# Card PRIV-1 (PV-1). Security rule: public_user gives use only, never view.
DESCRIPTION="schema.zed: public_user is part of view"
FILE="contracts/authz/schema.zed"
PERL='s/permission view = comment \+ viewer \+/permission view = comment + public_user + viewer +/'
TESTS="-p ruum-core --lib authz::tests_require::public_user_gives_use_and_never_view -- --exact"
PLACEHOLDER=0
