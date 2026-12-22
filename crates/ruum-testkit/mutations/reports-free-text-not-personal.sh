# Card PRIV-2 (review T-5, PV-4): the free text of a record may hold personal details, and the report page says so.
DESCRIPTION="free text counts as without personal fields"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/if let Some\(t\) = l\.text\.as_ref\(\)\.filter\(\|t\| !t\.is_empty\(\)\)/if let Some(t) = l.text.as_ref().filter(|_| false)/'
TESTS="-p ruum-core --lib issues::tests::report_origin::free_text_counts_as_personal -- --exact"
PLACEHOLDER=0
