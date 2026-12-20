# Each report handoff without cookies makes a window entry of its own (card G-4, review
# finding 2). Security rule: a client cannot make gateway state per request.
DESCRIPTION="a new anonymous visit makes a report window entry"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/let mut visitors: Vec<Bucket> = \(visit\.session\.is_some\(\) \|\| !new_visit\)/let mut visitors: Vec<Bucket> = (visit.session.is_some() || !new_visit || true)/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
