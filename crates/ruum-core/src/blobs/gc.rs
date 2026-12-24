//! Garbage collection of chunks (`docs/DESIGN.md`, section 5.2): mark and sweep over all
//! manifests of a tenant, with a grace period, so an upload in progress never loses a chunk.
//!
//! The rule is the same in memory and on Postgres: a chunk is deleted when
//! - no version of the tenant and no open upload names it (mark), and
//! - it was stored before the grace period, and no upload stored or named it within the grace
//!   period (`chunks.last_marked_at`; `createUpload` and `putChunk` set it).
//!
//! # Reuse (card FILES-SAFE, FILES-4)
//!
//! A new version often names chunks that the tenant already has, also chunks that lost their last
//! version a moment ago. So a collection that runs at the same time must not delete them:
//!
//! - **The sweep** handles one candidate after the other. For each one it locks the record, checks
//!   the times again under the lock, deletes the object, deletes the record, and lets the lock go.
//! - **A writer that reuses chunks** first marks the records that exist (`last_marked_at`), and
//!   waits for the sweep where it holds one. Then it looks which objects exist and stores the
//!   missing ones. Then it records all chunks of the manifest.
//!
//! So a chunk is either marked first, and the sweep leaves it, or deleted first, and the writer
//! stores it again. A record is never made before its object: `createUpload` tells the client which
//! chunks are missing from the records. The marks hold for the grace period, which is much longer
//! than any write takes ([`super::UPLOAD_HOURS`] for an upload).
//!
//! A server of the release before this rule does neither half. So a server waits for a rollout before
//! its first collection (`super::setup::MAINTENANCE_AFTER`). The collection of an old server that
//! still runs has the old fault until that server ends.
//!
//! A copy of a file marks and records the chunks of the source's head before its transaction, and
//! checks in it that the marks are fresh ([`COPY_MARK_FRESH`]).
//!
//! The object is deleted before the record. When the record's transaction then fails, the record
//! stays without an object: `completeUpload` reads every chunk, finds the gap, drops the stale
//! record and answers `chunk_missing`, so the client uploads the chunk again; `putContent` asks the
//! object store and stores it again.

use time::Duration;

/// The default grace period: chunks younger than this are never collected.
pub const DEFAULT_GRACE: Duration = Duration::hours(48);

/// How old the mark of a chunk may be when a copy uses the chunk. Shorter than [`DEFAULT_GRACE`]
/// by more than any copy takes.
pub const COPY_MARK_FRESH: Duration = Duration::hours(24);

/// What a garbage collection run did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcReport {
    /// Chunks that some version or open upload uses.
    pub live: usize,
    /// Chunks that were deleted.
    pub deleted: usize,
}
