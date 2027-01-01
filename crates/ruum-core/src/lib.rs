//! Ruum core: the domain logic of the platform.
//!
//! Everything is a node in a tree, and one permission system protects all nodes
//! (`docs/DESIGN.md`, section 1). Each module below owns one area of step 1. Module borders are
//! traits; each trait gets an in-memory implementation (for unit tests) and a Postgres or real
//! implementation, and one conformance suite tests both.
//!
//! The common types (IDs, actors, errors, paging) live at the top level of this crate.

pub mod actor;
pub mod address;
pub mod admin;
pub mod db_pool;
pub mod error;
pub mod ids;
pub mod paging;
pub mod process;
pub mod services;
pub mod text;

pub mod agents;
pub mod apps;
pub mod audit;
pub mod authz;
pub mod blobs;
pub mod databases;
pub mod gateway_invalidations;
pub mod identity;
pub mod issues;
pub mod journal;
pub mod mailing;
pub mod nodes;
pub mod privacy;
pub mod providers;
pub mod publication;
pub mod retention;
pub mod runtime;
pub mod search;
pub mod sharing;
pub mod tags;
pub mod telemetry;
pub mod templates;
pub mod tenants;
pub mod usage;
pub mod versions;
pub mod windows;

pub use actor::{Actor, Context, PrincipalKind, PrincipalRef};
pub use error::{ApiError, Error, ErrorCode, Result};
pub use ids::{
    AgentId, AgentKeyId, AppPasswordId, GrantId, InvitationId, NodeId, PrincipalId, ShareLinkId,
    TagId, TenantId, UploadId, UserId, VersionId,
};
pub use paging::{Cursor, Page, PageRequest};
pub use services::Services;

/// The current time in UTC. All times in Ruum are UTC.
pub fn now() -> time::OffsetDateTime {
    time::OffsetDateTime::now_utc()
}
