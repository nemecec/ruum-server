# The Docker driver keeps the address of an ended run in its peer record (card RT-GATE, backlog
# T-252). Security rule: when a sandbox stops, scales to zero or ends, its address leaves the
# record before the address can be given to another sandbox, so a token of the old sandbox never
# works from the new one.
DESCRIPTION="the Docker driver never removes an address from its peer record"
FILE="crates/ruum-runtime/src/driver.rs"
PERL='s/        self\.peers\.forget\(id\);\n/        let _ = id;\n/'
TESTS="-p ruum-runtime --lib"
PLACEHOLDER=0
