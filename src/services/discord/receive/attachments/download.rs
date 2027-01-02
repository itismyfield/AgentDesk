use super::AttachmentDescriptor;
use crate::services::cluster::attachment_transfer::store::ReadError::{self, Rejected, Temporary};
use crate::services::cluster::attachment_transfer::{
    self, store,
    uploads::{PendingUploads, Upload},
};
use url::Url;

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
    pub static TEST_DOWNLOADS:
        std::cell::RefCell<std::collections::HashMap<String, Vec<u8>>> = Default::default();
}

pub(super) async fn download_discord_attachment(raw_url: &str) -> Result<Vec<u8>, ReadError> {
    download_bounded(raw_url, store::MAX_FILE_BYTES).await
}

fn attachment_download_client() -> Result<&'static reqwest::Client, ReadError> {
    static CLIENT: std::sync::LazyLock<Result<reqwest::Client, String>> =
        std::sync::LazyLock::new(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(FILE_DOWNLOAD_TIMEOUT)
                .build()
                .map_err(|error| error.to_string())
        });
    CLIENT
        .as_ref()
        .map_err(|_| Temporary("attachment client initialization failed".into()))
}

pub(crate) async fn download_bounded(raw_url: &str, limit: usize) -> Result<Vec<u8>, ReadError> {
    let limit = limit.min(store::MAX_FILE_BYTES);
    #[cfg(any(test, feature = "test-support"))]
    if let Some(bytes) = TEST_DOWNLOADS.with(|served| served.borrow_mut().remove(raw_url)) {
        return Ok(bytes);
    }
    if !is_allowed_discord_attachment_url(raw_url) {
        return Err(Rejected("attachment URL host is not allowed".into()));
    }
    let client = attachment_download_client()?;
    let mut response = client
        .get(raw_url)
        .send()
        .await
        .map_err(|_| Temporary("attachment download failed".into()))?;
    let status = response.status();
    if status.is_server_error() || matches!(status.as_u16(), 408 | 425 | 429) {
        return Err(Temporary(
            "attachment server temporarily unavailable".into(),
        ));
    }
    if status.is_client_error() {
        return Err(Rejected("attachment server returned an error".into()));
    }
    if !status.is_success()
        || response
            .content_length()
            .is_some_and(|len| len > limit as u64)
    {
        return Err(Rejected(
            "attachment redirect or file size limit exceeded".into(),
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Temporary("attachment body read failed".into()))?
    {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err(Rejected(
                if limit == store::MAX_FILE_BYTES {
                    "attachment exceeds 8 MiB"
                } else {
                    "attachment exceeds its size limit"
                }
                .into(),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub async fn prepare_portable_attachments(
    pool: Option<&sqlx::PgPool>,
    identity: attachment_transfer::AttachmentMessageIdentity,
    attachments: &[AttachmentDescriptor],
) -> Result<PendingUploads, store::ReadError> {
    let validated = download_bundle(identity, attachments).await?;
    let upload = match pool {
        Some(pool) => Upload::Bundle(store::put_checked(pool, &validated).await?),
        None => Upload::Staged(
            attachment_transfer::staged::save(validated)
                .await
                .map_err(Temporary)?,
        ),
    };
    Ok(vec![upload])
}

async fn download_bundle(
    identity: attachment_transfer::AttachmentMessageIdentity,
    attachments: &[AttachmentDescriptor],
) -> Result<attachment_transfer::ValidatedAttachmentBundle, ReadError> {
    static DOWNLOADS: std::sync::LazyLock<tokio::sync::Semaphore> =
        std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(MAX_CONCURRENT_BUNDLE_DOWNLOADS));
    let _permit = DOWNLOADS
        .acquire()
        .await
        .map_err(|_| Temporary("attachment downloader unavailable".into()))?;
    let entries = tokio::time::timeout(BUNDLE_DOWNLOAD_TIMEOUT, download_all(attachments))
        .await
        .map_err(|_| Temporary("attachment bundle download timed out".into()))??;
    let bundle = attachment_transfer::AttachmentBundleV1 {
        version: attachment_transfer::ATTACHMENT_BUNDLE_V1,
        identity: identity.clone(),
        source_attachment_count: attachments.len() as u32,
        entries,
    };
    attachment_transfer::validate_attachment_bundle_v1(bundle, &identity)
        .map_err(|e| Rejected(format!("attachment validation failed: {e:?}")))
}

pub(super) async fn download_all(
    attachments: &[AttachmentDescriptor],
) -> Result<Vec<attachment_transfer::AttachmentEntryV1>, ReadError> {
    if attachments.is_empty() || attachments.len() > store::MAX_FILES {
        return Err(Rejected("attachment count must be between 1 and 10".into()));
    }
    let mut entries = Vec::new();
    let mut total = 0;
    for attachment in attachments {
        let bytes = download_discord_attachment(&attachment.url).await?;
        total += bytes.len();
        if total > store::MAX_BUNDLE_BYTES {
            return Err(Rejected("attachments exceed 24 MiB".into()));
        }
        entries.push(attachment_transfer::AttachmentEntryV1 {
            filename: attachment.filename.clone(),
            sha256: attachment_transfer::attachment_sha256_hex(&bytes),
            bytes,
        });
    }
    Ok(entries)
}
