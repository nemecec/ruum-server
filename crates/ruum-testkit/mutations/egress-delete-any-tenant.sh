# A removal that names one tenant removes another tenant's registration (backlog S-102).
DESCRIPTION="the egress proxy removes another tenant's registration"
FILE="crates/ruum-egress/src/policy.rs"
PERL='s/e\.identity\.tenant != t\)/e.identity.tenant != t \&\& t.is_nil())/'
TESTS="-p ruum-egress registrations_belong_to_a_tenant"
PLACEHOLDER=0
