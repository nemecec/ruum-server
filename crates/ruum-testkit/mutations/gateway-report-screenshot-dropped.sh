# A report with a screenshot or a drawing is accepted and the picture is dropped (card G-4,
# review finding 3). Rule: never drop user data silently; until U-4b stores them they are
# refused with 422.
DESCRIPTION="a report drops its screenshot and drawing silently"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/\(p\.name == "screenshot" \|\| p\.name == "drawing"\) && !p\.data\.is_empty\(\)/false/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
