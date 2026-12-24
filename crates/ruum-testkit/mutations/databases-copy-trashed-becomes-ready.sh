# A database trashed while provisioning still reports ready when the copy finishes (card DB-COPY, P-20).
# Security rule: a database in the trash must end suspended and never serve.
DESCRIPTION="report_committed ignores trashed flag and reports ready"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/let status = if trashed \{/let status = if false && trashed {/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::copy_trashed_on_the_way_ends_suspended -- --exact"
PLACEHOLDER=0
