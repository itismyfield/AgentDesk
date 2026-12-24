/// A transcript file's identity: the file itself, never the path that led to
/// it (4987 §-1.3 — `transcript_file_id: (dev, ino)`).
///
/// Size is deliberately NOT part of identity. 4987 §-1.4 counterexample 4 is a
/// wrapper and a native transcript of *equal size* and different inode; folding
/// size in would let that pair compare equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) struct TranscriptFileId {
    pub(in crate::services::discord) dev: u64,
    pub(in crate::services::discord) ino: u64,
}

/// One stat of a transcript: its identity plus the length observed at that
/// moment. Length is not identity; it is the "file is advancing" half of the
/// positive incarnation-alive evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) struct TranscriptStat {
    pub(in crate::services::discord) file_id: TranscriptFileId,
    pub(in crate::services::discord) len: u64,
}
