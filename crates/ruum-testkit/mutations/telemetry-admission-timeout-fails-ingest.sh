# An O-3a admission timeout fails the ingest with 503 instead of storing unrouted records as
# unmapped (card TELE-KEEP, backlog T-202). Security rule: busy tenants must not starve others.
DESCRIPTION="admission timeout fails ingest with 503"
FILE="crates/ruum-core/src/telemetry/errors.rs"
PERL='s/Err\(crate::Error::Api\(a\)\) if a\.code == crate::ErrorCode::Unavailable => \{\n                \*timed_out = true;\n                Ok\(Admit::TimedOut\)/Err(crate::Error::Api(a)) if a.code == crate::ErrorCode::Unavailable => {\n                let _ = timed_out;\n                Err(crate::Error::Api(a))/'
TESTS="-p ruum-core --lib issues::tests::monitoring::five_busy_tenants_admission_timeout_stores_unmapped_instead_of_503 -- --exact"
PLACEHOLDER=0
