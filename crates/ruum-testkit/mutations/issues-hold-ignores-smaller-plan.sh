# A hold of the raw copy stays as long as the old plan allowed after the space gets a smaller plan
# (card CONSENT-1, Kimi review 2). Rule: a hold never outlives the log records with the copies.
DESCRIPTION="a hold outlives the log records after a downgrade"
FILE="crates/ruum-core/src/issues/reports.rs"
PERL='s/until = Some\(shown\.min\(kept\)\)/until = Some(shown)/'
TESTS="-p ruum-core --lib issues::"
PLACEHOLDER=0
