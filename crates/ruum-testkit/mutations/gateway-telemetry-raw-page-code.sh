# The records keep the page's own code and not its hash (cards G-2 and CONSENT-1). Security rule:
# whoever reads the logs cannot send records or a report for the page.
DESCRIPTION="the code of a page is stored with its records"
FILE="crates/ruum-gateway/src/telemetry.rs"
PERL='s/let visit = session::visit_id\(&page_visit\);/let visit = page.clone();/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
