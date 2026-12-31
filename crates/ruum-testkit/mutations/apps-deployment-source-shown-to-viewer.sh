# Callers without edit on an app see only source.kind on deployments (card APPREAD).
# Rule: node_id and version_id are null and files is absent without edit.
CARD="APPREAD"
DESCRIPTION="a viewer of an app reads deployment source node_id, version_id and files"
FILE="crates/ruum-core/src/apps/mod.rs"
PERL='s/node_id: if edit \{ r\.source\.node_id \} else \{ None \}/node_id: r.source.node_id/; s/version_id: if edit \{ r\.source\.version_id \} else \{ None \}/version_id: r.source.version_id/; s/files: if edit \{ r\.source\.files\.clone\(\) \} else \{ None \}/files: r.source.files.clone()/'
TESTS="-p ruum-core --lib apps::tests::deployments_are_read_with_view_and_details_with_edit -- --exact"
PLACEHOLDER=0
