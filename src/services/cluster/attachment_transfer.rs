//! `AttachmentBundleV1` — the byte contract for forwarding one Discord message's
//! attachments to another cluster node. Storage and materialization share the
//! same validator; durable queue references contain no node-local path or URL.

pub mod materialize;
pub mod store;
pub(crate) mod staged {
    //! Local attachment custody during a PG outage. A queue reference is published only after
    //! the complete, validated bundle reaches disk.
    use super::{AttachmentBundleV1, ValidatedAttachmentBundle, store, uploads::StagedBundle};
    use crate::services::discord::runtime_store::{
        AtomicWriteContext,
        durable_publish::{FlushStatus, critical_publish_status},
    };
    use sha2::{Digest, Sha256};

    impl StagedBundle {
        fn file(&self) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
            let root =
                crate::config::runtime_root().ok_or("attachment custody root unavailable")?;
            let path = root
                .join("intake-attachments")
                .join(hex::encode(self.digest));
            Ok((root, path))
        }
    }

    pub(crate) async fn save(bundle: ValidatedAttachmentBundle) -> Result<StagedBundle, String> {
        store::check_limits(bundle.as_bundle())?;
        tokio::task::spawn_blocking(move || {
            let body = serde_json::to_string(bundle.as_bundle()).map_err(|e| e.to_string())?;
            let reference = StagedBundle {
                staged_attachment: bundle.as_bundle().identity.clone(),
                source_count: bundle.as_bundle().source_attachment_count,
                digest: Sha256::digest(body.as_bytes()).into(),
            };
            let (root, path) = reference.file()?;
            let context = AtomicWriteContext::new("intake-attachments").durable_root(&root);
            if let FlushStatus::SyncFailed { error, .. } =
                critical_publish_status(&path, &body, context)?
            {
                return Err(error);
            }
            Ok(reference)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub(crate) async fn load(reference: StagedBundle) -> Result<ValidatedAttachmentBundle, String> {
        tokio::task::spawn_blocking(move || {
            let (_, path) = reference.file()?;
            let body = std::fs::read(path).map_err(|e| e.to_string())?;
            if <[u8; 32]>::from(Sha256::digest(&body)) != reference.digest {
                return Err("staged attachment digest changed".into());
            }
            let bundle: AttachmentBundleV1 =
                serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            store::check_limits(&bundle)?;
            if bundle.source_attachment_count != reference.source_count {
                return Err("staged attachment count changed".into());
            }
            super::validate_attachment_bundle_v1(bundle, &reference.staged_attachment)
                .map_err(|e| format!("staged attachment validation failed: {e:?}"))
        })
        .await
        .map_err(|e| e.to_string())?
    }
}
pub(crate) mod temporary;
pub mod uploads;

pub(crate) use crate::domain::cluster_policy::{
    ATTACHMENT_CAPABILITY as CAPABILITY, supports_attachment_transfer as supports,
};

pub(crate) async fn worker_uploads(
    pool: &sqlx::PgPool,
    row: &crate::db::intake_outbox::IntakeOutboxRow,
) -> Result<uploads::PendingUploads, String> {
    let refs: Vec<uploads::BundleRef> =
        serde_json::from_value(row.attachment_refs.clone()).map_err(|e| e.to_string())?;
    store::validate_refs(pool, &refs, &row.provider, &row.channel_id)
        .await
        .map_err(|e| e.to_string())?;
    Ok(refs.into_iter().map(uploads::Upload::Bundle).collect())
}

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Envelope version this build understands; any other value is rejected.
pub const ATTACHMENT_BUNDLE_V1: u16 = 1;

pub use uploads::AttachmentMessageIdentity;

/// One attachment. `filename` is untrusted display text: S2 derives the storage
/// name from ordinal and digest, and a consumer escapes it before echoing it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentEntryV1 {
    pub filename: String,
    pub sha256: String,
    pub bytes: Vec<u8>,
}

/// Ordered attachment bytes for exactly one message. No CDN URL and no sending-
/// node path: the receiver materializes from the envelope alone, so an expired
/// or re-signed URL cannot turn a stored bundle into an unreadable one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentBundleV1 {
    pub version: u16,
    pub identity: AttachmentMessageIdentity,
    /// Attachments on the source message. `entries` must carry exactly this many,
    /// so a producer that lost one download cannot ship a quietly shorter turn.
    pub source_attachment_count: u32,
    pub entries: Vec<AttachmentEntryV1>,
}

/// A bundle that passed [`validate_attachment_bundle_v1`]. Consumers receive
/// only this type, so a partially checked bundle is unrepresentable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedAttachmentBundle(AttachmentBundleV1);

impl ValidatedAttachmentBundle {
    pub fn as_bundle(&self) -> &AttachmentBundleV1 {
        &self.0
    }
}

/// Why a bundle was refused. Every variant is fail-closed: no caller may degrade
/// an attachment turn into a text-only one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentBundleError {
    UnsupportedVersion,
    IdentityMismatch,
    IncompleteBundle,
    HashMismatch,
}

/// Lowercase hex SHA-256, the digest form stored in [`AttachmentEntryV1`].
pub fn attachment_sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Validate a bundle against the message it claims to belong to. All-or-nothing
/// per message: a wrong version, a foreign identity, a short or padded entry
/// set, or one corrupted entry rejects the whole bundle. Size ceilings belong to
/// S2 transport, which sees the encoded envelope before it is decoded.
pub fn validate_attachment_bundle_v1(
    bundle: AttachmentBundleV1,
    expected: &AttachmentMessageIdentity,
) -> Result<ValidatedAttachmentBundle, AttachmentBundleError> {
    if bundle.version != ATTACHMENT_BUNDLE_V1 {
        return Err(AttachmentBundleError::UnsupportedVersion);
    }
    if bundle.identity != *expected {
        return Err(AttachmentBundleError::IdentityMismatch);
    }
    let declared = u64::from(bundle.source_attachment_count);
    if declared == 0 || bundle.entries.len() as u64 != declared {
        return Err(AttachmentBundleError::IncompleteBundle);
    }
    for entry in &bundle.entries {
        let digest = attachment_sha256_hex(&entry.bytes);
        if !entry.sha256.eq_ignore_ascii_case(&digest) {
            return Err(AttachmentBundleError::HashMismatch);
        }
    }
    Ok(ValidatedAttachmentBundle(bundle))
}

#[cfg(test)]
#[path = "attachment_transfer/tests.rs"]
mod tests;

#[cfg(test)]
mod storage_tests;
