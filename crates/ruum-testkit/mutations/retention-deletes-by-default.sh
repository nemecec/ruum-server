# Card ERASE-1. Rule: without the setting RUUM_RETENTION=on nothing is deleted.
DESCRIPTION="a server without the setting deletes old records"
FILE="crates/ruum-core/src/retention.rs"
PERL='s/None \| Some\("" \| "dry-run"\) => Ok\(Self::DryRun\)/None | Some("" | "dry-run") => Ok(Self::On)/'
TESTS="-p ruum-core --lib retention::tests::only_on_deletes -- --exact"
PLACEHOLDER=0
