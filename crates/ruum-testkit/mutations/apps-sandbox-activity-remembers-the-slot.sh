# A report trusts what its replica remembers, while another replica cleared the slot (card REVIEW-46).
# Rule: only the shared slot says that an instance has a place under the workspace limit.
DESCRIPTION="a report within the refresh time does not read the shared slot"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/        if recent \{\n/        if false \&\& recent {\n/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_active_connection_keeps_its_app_awake_in_memory -- --exact"
PLACEHOLDER=0
