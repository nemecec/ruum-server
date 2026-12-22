# Reports count among the requests for a report session (card GW-2, Kimi review 4). Security rule: a report
# has the small shares and the size limit that its memory needs.
DESCRIPTION="a report has the limits of a session request"
FILE="crates/ruum-gateway/src/own_bodies.rs"
PERL='s/Kind::Report => \(&self\.report, self\.config\.report\),/Kind::Report => (&self.session, self.config.session),/'
TESTS="-p ruum-gateway --test report_memory"
PLACEHOLDER=0
