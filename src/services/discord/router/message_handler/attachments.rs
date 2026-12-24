use super::*;
use crate::services::cluster::attachment_transfer::{
    self, store,
    uploads::{PendingUploads, Upload},
};

mod busy_inject;
pub(in crate::services::discord::router) use busy_inject::prepare_busy_inject_uploads;

const FILE_DOWNLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const BUNDLE_DOWNLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);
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
    /// Bytes a test serves for an attachment URL in place of the CDN.
    pub(in crate::services::discord) static TEST_DOWNLOADS:
        std::cell::RefCell<std::collections::HashMap<String, Vec<u8>>> = Default::default();
}

fn rejected(detail: &str) -> store::ReadError {
    store::ReadError::Rejected(detail.to_owned())
}

fn unavailable(detail: &str) -> store::ReadError {
    store::ReadError::Unavailable(detail.to_owned())
}

pub(super) async fn download_discord_attachment(
    raw_url: &str,
) -> Result<Vec<u8>, store::ReadError> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(bytes) = TEST_DOWNLOADS.with(|served| served.borrow_mut().remove(raw_url)) {
        return Ok(bytes);
    }
    if !is_allowed_discord_attachment_url(raw_url) {
        return Err(rejected("attachment URL host is not allowed"));
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(FILE_DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|_| unavailable("attachment client initialization failed"))?;
    let mut response = client
        .get(raw_url)
        .send()
        .await
        .map_err(|_| unavailable("attachment download failed"))?
        .error_for_status()
        .map_err(|_| unavailable("attachment server returned an error"))?;
    if !response.status().is_success() {
        return Err(unavailable("attachment server redirected the download"));
    }
    if response
        .content_length()
        .is_some_and(|len| len > store::MAX_FILE_BYTES as u64)
    {
        return Err(rejected("attachment exceeds 8 MiB"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| unavailable("attachment body read failed"))?
    {
        if bytes.len() + chunk.len() > store::MAX_FILE_BYTES {
            return Err(rejected("attachment exceeds 8 MiB"));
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
    let validated = download_bundle(identity, attachments).await?;
    let upload = match pool {
        Some(pool) => Upload::Bundle(store::put_checked(pool, &validated).await?),
        None => {
            store::check_limits(validated.as_bundle()).map_err(store::ReadError::Rejected)?;
            Upload::Staged(
                attachment_transfer::staged::save(validated)
                    .await
                    .map_err(store::ReadError::Unavailable)?,
            )
        }
    };
    Ok(vec![upload])
}

async fn download_bundle(
    identity: attachment_transfer::AttachmentMessageIdentity,
    attachments: &[AttachmentDescriptor],
) -> Result<attachment_transfer::ValidatedAttachmentBundle, store::ReadError> {
    static DOWNLOADS: std::sync::LazyLock<tokio::sync::Semaphore> =
        std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(MAX_CONCURRENT_BUNDLE_DOWNLOADS));
    let _permit = DOWNLOADS
        .acquire()
        .await
        .map_err(|_| unavailable("attachment downloader unavailable"))?;
    let entries = tokio::time::timeout(BUNDLE_DOWNLOAD_TIMEOUT, download_all(attachments))
        .await
        .map_err(|_| unavailable("attachment bundle download timed out"))??;
    let bundle = attachment_transfer::AttachmentBundleV1 {
        version: attachment_transfer::ATTACHMENT_BUNDLE_V1,
        identity: identity.clone(),
        source_attachment_count: attachments.len() as u32,
        entries,
    };
    attachment_transfer::validate_attachment_bundle_v1(bundle, &identity)
        .map_err(|e| store::ReadError::Rejected(format!("attachment validation failed: {e:?}")))
}

async fn download_all(
    attachments: &[AttachmentDescriptor],
) -> Result<Vec<attachment_transfer::AttachmentEntryV1>, store::ReadError> {
    if attachments.is_empty() || attachments.len() > store::MAX_FILES {
        return Err(rejected("attachment count must be between 1 and 10"));
    }
    let mut entries = Vec::new();
    let mut total = 0;
    for attachment in attachments {
        let bytes = download_discord_attachment(&attachment.url).await?;
        total += bytes.len();
        if total > store::MAX_BUNDLE_BYTES {
            return Err(rejected("attachments exceed 24 MiB"));
        }
        entries.push(attachment_transfer::AttachmentEntryV1 {
            filename: attachment.filename.clone(),
            sha256: attachment_transfer::attachment_sha256_hex(&bytes),
            bytes,
        });
    }
    Ok(entries)
}

/// Side-effect-free attachment metadata captured at Discord intake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::services::discord::router) struct AttachmentDescriptor {
    pub(in crate::services::discord::router) filename: String,
    pub(in crate::services::discord::router) url: String,
}

impl From<&serenity::Attachment> for AttachmentDescriptor {
    fn from(attachment: &serenity::Attachment) -> Self {
        Self {
            filename: attachment.filename.clone(),
            url: attachment.url.clone(),
        }
    }
}

pub(in crate::services::discord::router) fn describe_attachments(
    msg: &serenity::Message,
) -> Vec<AttachmentDescriptor> {
    msg.attachments.iter().map(Into::into).collect()
}

/// Opaque capability for the local attachment materialization boundary.
///
/// The intake coordinator issues this capability only after central admission
/// has granted local execution.
#[derive(Debug)]
pub(in crate::services::discord::router) struct LocalAttachmentPreparationPermit(());

impl LocalAttachmentPreparationPermit {
    pub(in crate::services::discord::router) fn after_local_admission() -> Self {
        Self(())
    }
}

fn persist_attachment(
    save_dir: &Path,
    descriptor: &AttachmentDescriptor,
    bytes: &[u8],
    timestamp_millis: i64,
) -> std::io::Result<(std::path::PathBuf, String)> {
    let safe_name = Path::new(&descriptor.filename)
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("uploaded_file"));
    let stamped_name = format!("{}_{}", timestamp_millis, safe_name.to_string_lossy());
    let dest = save_dir.join(stamped_name);
    fs::write(&dest, bytes)?;
    let upload_record = format!(
        "[File uploaded] {} → {} ({} bytes)",
        descriptor.filename,
        dest.display(),
        bytes.len()
    );
    Ok((dest, upload_record))
}

/// Download and save attachments at the admitted-local side-effect boundary.
pub(in crate::services::discord::router) async fn prepare_admitted_local_attachment(
    http: &Arc<serenity::http::Http>,
    channel_id: serenity::ChannelId,
    attachments: &[AttachmentDescriptor],
    shared: &Arc<SharedData>,
    _permit: &LocalAttachmentPreparationPermit,
) -> Result<PendingUploads, Error> {
    // Always use the runtime uploads directory (works without session)
    let Some(save_dir) = channel_upload_dir(channel_id) else {
        rate_limit_wait(shared, channel_id).await;
        let _ = crate::services::discord::http::dispatch_channel_message(
            http,
            channel_id,
            serenity::CreateMessage::new().content("Cannot resolve upload directory."),
        )
        .await;
        return Err("cannot resolve upload directory".into());
    };

    if let Err(e) = fs::create_dir_all(&save_dir) {
        rate_limit_wait(shared, channel_id).await;
        let _ = crate::services::discord::http::dispatch_channel_message(
            http,
            channel_id,
            serenity::CreateMessage::new()
                .content(format!("Failed to prepare upload directory: {}", e)),
        )
        .await;
        return Err(e.into());
    }

    // Download every member before writing or returning any upload record.
    let downloaded =
        tokio::time::timeout(BUNDLE_DOWNLOAD_TIMEOUT, download_all(attachments)).await??;
    let mut upload_records = Vec::new();
    for (attachment, entry) in attachments.iter().zip(downloaded) {
        let buf = entry.bytes;
        let file_name = &attachment.filename;

        let file_size = buf.len();
        let ts = chrono::Utc::now().timestamp_millis();
        let (dest, upload_record) = match persist_attachment(&save_dir, attachment, &buf, ts) {
            Ok(saved) => saved,
            Err(e) => {
                rate_limit_wait(shared, channel_id).await;
                let _ = crate::services::discord::http::dispatch_channel_message(
                    http,
                    channel_id,
                    serenity::CreateMessage::new().content(format!("Failed to save file: {}", e)),
                )
                .await;
                return Err(e.into());
            }
        };

        let msg_text = format!("Saved: {}\n({} bytes)", dest.display(), file_size);
        rate_limit_wait(shared, channel_id).await;
        let _ = crate::services::discord::http::dispatch_channel_message(
            http,
            channel_id,
            serenity::CreateMessage::new().content(&msg_text),
        )
        .await;
        debug_assert!(upload_record.starts_with(&format!("[File uploaded] {file_name} → ")));
        upload_records.push(upload_record.into());
    }

    Ok(upload_records)
}

#[cfg(test)]
mod attachment_tests {

    #[cfg(unix)]
    async fn attachment_status_on_wire(scenario: u64) -> serde_json::Value {
        use crate::services::discord::admin_host_guard::tests::Recorder;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let api = Recorder::start().await;
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
        let channel = poise::serenity_prelude::ChannelId::new(74_190_100 + scenario);
        let directory = crate::services::discord::settings::channel_upload_dir(channel).unwrap();
        if scenario == 1 {
            std::fs::create_dir_all(directory.parent().unwrap()).unwrap();
            std::fs::write(&directory, b"blocks directory creation").unwrap();
        }
        let filename = if scenario == 2 {
            "@everyone".repeat(40)
        } else {
            "@everyone @here <@&5678> <@1234>.txt".into()
        };
        let url = format!("https://cdn.discordapp.com/attachments/7419/{scenario}/fixture.txt");
        super::TEST_DOWNLOADS.with(|served| {
            served
                .borrow_mut()
                .insert(url.clone(), b"exact upload bytes".to_vec())
        });
        let attachments = [AttachmentDescriptor {
            filename: filename.clone(),
            url: url.clone(),
        }];
        let permit = super::LocalAttachmentPreparationPermit::after_local_admission();
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::prepare_admitted_local_attachment(
                &api.http,
                channel,
                &attachments,
                &shared,
                &permit,
            ),
        )
        .await;
        super::TEST_DOWNLOADS.with(|served| served.borrow_mut().remove(&url));
        let outcome = outcome.expect("attachment status POST finishes");
        if scenario == 0 {
            assert_eq!(outcome.expect("attachment saved").len(), 1);
            let files: Vec<_> = std::fs::read_dir(&directory)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            assert_eq!(files.len(), 1);
            assert_eq!(std::fs::read(&files[0]).unwrap(), b"exact upload bytes");
        } else {
            assert!(
                outcome.is_err(),
                "fixture must reach the save failure status"
            );
        }
        let mut writes = api.take();
        writes.retain(|call| !call.starts_with("GET "));
        let [post] = writes.as_slice() else {
            panic!("expected one attachment result POST: {writes:?}");
        };
        let prefix = format!("POST /api/v10/channels/{}/messages ", channel.get());
        let body: serde_json::Value = serde_json::from_str(
            post.strip_prefix(&prefix)
                .expect("actual attachment status POST"),
        )
        .unwrap();
        let text = body["content"].as_str().unwrap();
        match scenario {
            0 => {
                assert!(text.starts_with("Saved: "));
                assert!(
                    text.contains(&filename),
                    "filename remains in the status body"
                );
            }
            1 => assert!(text.starts_with("Failed to prepare upload directory: ")),
            2 => assert!(text.starts_with("Failed to save file: ")),
            _ => unreachable!(),
        }
        body
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn attachment_saved_status_p2_allowed_mentions_keep_filename() {
        let body = attachment_status_on_wire(0).await;
        assert_eq!(
            body["allowed_mentions"]["parse"],
            serde_json::json!(["users"])
        );
    }

    use super::{AttachmentDescriptor, is_allowed_discord_attachment_url};

    #[test]
    fn discord_attachment_url_guard_allows_discord_cdn_hosts() {
        assert!(is_allowed_discord_attachment_url(
            "https://cdn.discordapp.com/attachments/1/2/file.txt"
        ));
        assert!(is_allowed_discord_attachment_url(
            "https://media.discordapp.net/attachments/1/2/image.png"
        ));
    }

    #[test]
    fn discord_attachment_url_guard_rejects_ssrf_shapes() {
        assert!(!is_allowed_discord_attachment_url(
            "http://cdn.discordapp.com/attachments/1/2/file.txt"
        ));
        assert!(!is_allowed_discord_attachment_url(
            "https://cdn.discordapp.com.evil.test/attachments/1/2/file.txt"
        ));
        assert!(!is_allowed_discord_attachment_url(
            "https://127.0.0.1/attachments/1/2/file.txt"
        ));
        assert!(!is_allowed_discord_attachment_url("not a url"));
    }
}
