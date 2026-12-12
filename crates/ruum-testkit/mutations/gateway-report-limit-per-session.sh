# The per-visitor report limit of a signed-in visitor follows the app session, so a new sign-in
# gives a new allowance (card G-4, Kimi review round 2, finding 1).
DESCRIPTION="the report limit of a signed-in visitor is per app session"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/        match &self\.subject \{\n            Some\(sub\) =>/        match &self.session {\n            Some(sub) =>/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
