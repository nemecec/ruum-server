DESCRIPTION="restoring to a new node changes the pseudonym key"
FILE="crates/ruum-core/src/databases/backups.rs"
PERL='s/key_node_id: row.key_node_id,/key_node_id: Some(job.target),/'
TESTS="-p ruum-core --lib databases::backups::tests::restores_preserve_the_branch_key_and_protect_only_the_latest_safety_point -- --exact"
PLACEHOLDER=0
