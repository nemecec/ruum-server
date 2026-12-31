# A role goes to another version of the app with the sessions of the old one on it (card DB-RENEW,
# Kimi review, finding 6). Security rule: a role may change its own password, so no session of
# another holder stays on it.
DESCRIPTION="the role of an old version goes to a new one with its sessions"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/&& !owns\(s\)\n        && !s\.fresh\n/\&\& !owns(s)\n        \&\& !s.fresh\n        \&\& false\n/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::two_versions_of_an_app_keep_a_password_each -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
