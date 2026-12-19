# The gateway ignores the shared report store and keeps codes and sessions in its own process
# (card GW-SHARED, backlog T-235). Security and availability rule: a code made on one gateway
# replica is redeemed once on any replica, and the report limits count all replicas together.
DESCRIPTION="a gateway keeps its report state to itself"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/        self\.store = store;\n        self\n/        let _ = store;\n        self\n/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
