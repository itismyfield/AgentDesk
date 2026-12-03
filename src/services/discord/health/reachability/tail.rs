//! Bounded incremental tail reader — 4987 S1 (#5071 T4-B1).
//!
//! The obligation prober T4-B2c wires needs to read what a transcript grew by
//! since the last tick, cheaply, without ever concluding "nothing to see" from
//! a file it is no longer looking at. This file is that read and nothing else:
//! it returns raw bytes and the byte range they came from.
//!
//! # Line framing is NOT here
//!
//! A capped read almost always ends mid-line, and a JSONL record can be split
//! across ticks. Partial lines, CRLF, multi-byte boundaries and rotation
//! coordinates are the canonical-schema work 4987 §-1.5 assigns to T4-B2
//! (together with the Rust↔Python fixture equivalence that proves both
//! implementations frame identically). Doing half of it here would create the
//! second oracle §2.4 warns about, so this file hands over bytes and a range
//! and makes no claim about record boundaries.
//!
//! # Identity revalidation
//!
//! The cursor carries the `(dev, ino)` it was established against, and every
//! read re-checks it against the file it actually opened. Reading by path and
//! trusting the offset is how a rotated transcript silently turns into "the
//! relay is quiet": the same path, a different file, a byte offset that means
//! nothing. A cursor that no longer matches is reported, never resumed.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use super::discovery::{TranscriptFileId, file_id_of};
use super::verdict::ReachabilityUnknownReason;

/// The per-tick read cap (4987 §4.1 `ReadTruncated`).
///
/// Exceeding it does not fail the tick and does not stall the cursor: the read
/// returns the capped prefix and marks itself truncated, so the tick advances
/// and the caller reports `Unknown{ReadTruncated}` for it — a bounded read that
/// did not see everything is explicitly not evidence of health.
pub(in crate::services::discord) const TAIL_READ_CAP_BYTES: u64 = 1024 * 1024;

/// Where the last read stopped, and in which file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) struct TailCursor {
    pub(in crate::services::discord) file_id: TranscriptFileId,
    pub(in crate::services::discord) next_offset: u64,
}

impl TailCursor {
    pub(in crate::services::discord) fn new(file_id: TranscriptFileId, next_offset: u64) -> Self {
        Self {
            file_id,
            next_offset,
        }
    }
}

/// What one incremental read observed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::discord) enum TailOutcome {
    /// `bytes` are the file's contents over `[start, end)`. `cap_truncated`
    /// means more was available than [`TAIL_READ_CAP_BYTES`] allowed.
    Read {
        bytes: Vec<u8>,
        start: u64,
        end: u64,
        observed_len: u64,
        cap_truncated: bool,
    },
    /// The path now names a different file than the cursor was established
    /// against. The offset is meaningless across that boundary, so no bytes are
    /// returned and the caller re-resolves.
    IdentityDiverged {
        expected: TranscriptFileId,
        observed: TranscriptFileId,
    },
    /// Same file, but shorter than the cursor: truncated or rewritten in place.
    /// Also a broken coordinate — the bytes the cursor already consumed are not
    /// the bytes now at those offsets.
    Rewound {
        cursor_offset: u64,
        observed_len: u64,
    },
    /// The file could not be opened or stat'ed at all.
    Unreadable,
}

impl TailOutcome {
    /// The `Unknown` reason this outcome implies, if any.
    ///
    /// A complete read implies none — which is NOT the same as implying
    /// `Reachable`. 4987 §-1.4 requires positive incarnation-alive evidence
    /// before anything may spell `Reachable`, and that decision belongs to the
    /// obligation subtraction, not to a byte read.
    pub(in crate::services::discord) fn unknown_reason(&self) -> Option<ReachabilityUnknownReason> {
        match self {
            Self::Read {
                cap_truncated: true,
                ..
            } => Some(ReachabilityUnknownReason::ReadTruncated),
            Self::Read {
                cap_truncated: false,
                ..
            } => None,
            Self::IdentityDiverged { .. } | Self::Rewound { .. } => {
                Some(ReachabilityUnknownReason::TranscriptCoordinateDivergence)
            }
            Self::Unreadable => Some(ReachabilityUnknownReason::TranscriptUnresolved),
        }
    }
}

/// Read `path` forward from `cursor`, bounded by [`TAIL_READ_CAP_BYTES`].
///
/// Identity and length both come from the metadata of the OPEN handle, not from
/// a second `stat` of the path, so a rename between the two calls cannot make
/// the reader validate one file and read another.
pub(in crate::services::discord) fn read_incremental(
    path: &Path,
    cursor: TailCursor,
) -> TailOutcome {
    let Ok(mut file) = std::fs::File::open(path) else {
        return TailOutcome::Unreadable;
    };
    let Ok(meta) = file.metadata() else {
        return TailOutcome::Unreadable;
    };
    if !meta.is_file() {
        return TailOutcome::Unreadable;
    }

    let observed = file_id_of(&meta);
    if observed != cursor.file_id {
        return TailOutcome::IdentityDiverged {
            expected: cursor.file_id,
            observed,
        };
    }

    let len = meta.len();
    if len < cursor.next_offset {
        return TailOutcome::Rewound {
            cursor_offset: cursor.next_offset,
            observed_len: len,
        };
    }

    let available = len - cursor.next_offset;
    let cap_truncated = available > TAIL_READ_CAP_BYTES;
    let to_read = available.min(TAIL_READ_CAP_BYTES);

    if file.seek(SeekFrom::Start(cursor.next_offset)).is_err() {
        return TailOutcome::Unreadable;
    }

    // `to_read` is bounded by the cap, so the allocation is bounded too.
    let mut bytes = vec![0u8; to_read as usize];
    if file.read_exact(&mut bytes).is_err() {
        // The file shrank between the metadata read and the read itself. Treat
        // it as the rewind it is rather than returning a short buffer whose
        // range would be a lie.
        return TailOutcome::Rewound {
            cursor_offset: cursor.next_offset,
            observed_len: len,
        };
    }

    TailOutcome::Read {
        bytes,
        start: cursor.next_offset,
        end: cursor.next_offset + to_read,
        observed_len: len,
        cap_truncated,
    }
}
