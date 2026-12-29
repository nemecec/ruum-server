//! The SQLite engine (card E-3): files in per-tenant directories, the authorizer and the
//! hardening flags on every connection, `ruum_pseudonym` registered with the key handed in,
//! branches by the online backup API. Card Q-3 fills `sqlite/lens.rs`. Declared here so cards
//! E-3 and Q-3 change only this folder (`docs/STEP2.md`, cards E-3 and Q-3). Its migrations call
//! `check_table_names` before they commit and `CatalogSync::up_committed` after it, as the memory
//! engine does (card A2W-2).
