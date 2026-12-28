use super::Url;
use crate::services::cluster::attachment_transfer::{
    self, store,
    uploads::{PendingUploads, Upload},
};

const FILE_DOWNLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
pub(super) const BUNDLE_DOWNLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);
const MAX_CONCURRENT_BUNDLE_DOWNLOADS: usize = 4;

pub(super) const DISCORD_ATTACHMENT_HOSTS: &[&str] =
    &["cdn.discordapp.com", "media.discordapp.net"];
pub(super) fn is_allowed_discord_attachment_url(raw_url: &str) -> bool {
    let Ok(url) = Url::parse(raw_url) else {
        return false;
    };
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some_and(|port| port != 443)
    {
        return false;
    }
    url.host_str()
        .is_some_and(|host| DISCORD_ATTACHMENT_HOSTS.contains(&host))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub(in crate::services::discord) static TEST_DOWNLOADS:
        std::cell::RefCell<std::collections::HashMap<String, Vec<u8>>> = Default::default();
}

pub(super) async fn download_discord_attachment(raw_url: &str) -> Result<Vec<u8>, String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(bytes) = TEST_DOWNLOADS.with(|served| served.borrow_mut().remove(raw_url)) {
        return Ok(bytes);
    }
    if !is_allowed_discord_attachment_url(raw_url) {
        return Err("attachment URL host is not allowed".to_string());
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(FILE_DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|_| "attachment client initialization failed")?;
    let mut response = client
        .get(raw_url)
        .send()
        .await
        .map_err(|_| "attachment download failed")?
        .error_for_status()
        .map_err(|_| "attachment server returned an error")?;
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|len| len > store::MAX_FILE_BYTES as u64)
    {
        return Err("attachment redirect or file size limit exceeded".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "attachment body read failed")?
    {
        if bytes.len() + chunk.len() > store::MAX_FILE_BYTES {
            return Err("attachment exceeds 8 MiB".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(in crate::services::discord::router) async fn prepare_portable_attachments(
    pool: Option<&sqlx::PgPool>,
    identity: attachment_transfer::AttachmentMessageIdentity,
    attachments: &[AttachmentDescriptor],
) -> Result<PendingUploads, store::ReadError> {
    let validated = download_bundle(identity, attachments)
        .await
        .map_err(store::ReadError::Rejected)?;
    let upload = match pool {
        Some(pool) => Upload::Bundle(store::put_checked(pool, &validated).await?),
        None => Upload::Staged(
            attachment_transfer::staged::save(validated)
                .await
                .map_err(store::ReadError::Rejected)?,
        ),
    };
    Ok(vec![upload])
}

async fn download_bundle(
    identity: attachment_transfer::AttachmentMessageIdentity,
    attachments: &[AttachmentDescriptor],
) -> Result<attachment_transfer::ValidatedAttachmentBundle, String> {
    static DOWNLOADS: std::sync::LazyLock<tokio::sync::Semaphore> =
        std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(MAX_CONCURRENT_BUNDLE_DOWNLOADS));
    let _permit = DOWNLOADS
        .acquire()
        .await
        .map_err(|_| "attachment downloader unavailable")?;
    let entries = tokio::time::timeout(BUNDLE_DOWNLOAD_TIMEOUT, download_all(attachments))
        .await
        .map_err(|_| "attachment bundle download timed out")??;
    let bundle = attachment_transfer::AttachmentBundleV1 {
        version: attachment_transfer::ATTACHMENT_BUNDLE_V1,
        identity: identity.clone(),
        source_attachment_count: attachments.len() as u32,
        entries,
    };
    attachment_transfer::validate_attachment_bundle_v1(bundle, &identity)
        .map_err(|e| format!("attachment validation failed: {e:?}"))
}

pub(super) async fn download_all(
    attachments: &[AttachmentDescriptor],
) -> Result<Vec<attachment_transfer::AttachmentEntryV1>, String> {
    if attachments.is_empty() || attachments.len() > store::MAX_FILES {
        return Err("attachment count must be between 1 and 10".into());
    }
    let mut entries = Vec::new();
    let mut total = 0;
    for attachment in attachments {
        let bytes = download_discord_attachment(&attachment.url).await?;
        total += bytes.len();
        if total > store::MAX_BUNDLE_BYTES {
            return Err("attachments exceed 24 MiB".into());
        }
        entries.push(attachment_transfer::AttachmentEntryV1 {
            filename: attachment.filename.clone(),
            sha256: attachment_transfer::attachment_sha256_hex(&bytes),
            bytes,
        });
    }
    Ok(entries)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::services::discord::router) struct AttachmentDescriptor {
    pub(in crate::services::discord::router) filename: String,
    pub(in crate::services::discord::router) url: String,
}
