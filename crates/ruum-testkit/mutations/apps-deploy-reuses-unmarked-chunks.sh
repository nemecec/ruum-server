# A deployment does not mark the chunks of its archive before it looks which are stored (card
# FILES-SAFE, FILES-4; backlog S-47). Rule: a write that reuses chunks marks them first.
DESCRIPTION="a deployment reuses archive chunks without a mark"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/&crate::blobs::logic::distinct\(&archive_manifest\.chunks\),/\&[],/'
TESTS="-p ruum-core --lib apps::deployments::tests::a_deployment_marks_the_chunks_of_its_archive -- --exact"
PLACEHOLDER=0
