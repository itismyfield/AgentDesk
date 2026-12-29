use super::*;
use crate::services::chat::shared_state::TurnIo;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use poise::serenity_prelude as serenity;
use std::path::Path;

use crate::services::chat::settings::channel_upload_dir;
use crate::services::cluster::attachment_transfer::uploads::Upload;
#[path = "../../chat/input/start/attachments/busy_inject.rs"]
pub mod busy_inject;
#[path = "attachments/download.rs"]
mod download;
pub use super::super::dispatch::AttachmentDescriptor;
#[cfg(any(test, feature = "test-support"))]
pub use download::TEST_DOWNLOADS;
pub(in crate::services::chat) use download::prepare_portable_attachments;
use download::{BUNDLE_DOWNLOAD_TIMEOUT, download_all};

pub fn describe_attachments(msg: &serenity::Message) -> Vec<AttachmentDescriptor> {
    let describe = |attachment: &serenity::Attachment| AttachmentDescriptor {
        filename: attachment.filename.clone(),
        url: attachment.url.clone(),
    };
    msg.attachments.iter().map(describe).collect()
}

#[derive(Debug)]
pub(in crate::services::chat::input) struct LocalAttachmentPreparationPermit(());

impl LocalAttachmentPreparationPermit {
    pub(in crate::services::chat::input) fn after_local_admission(
        provider: &crate::domain::provider::ProviderDescriptor,
    ) -> crate::domain::provider::Feature<Self> {
        provider.require(crate::domain::provider::ProviderInput::Attachment)?;
        Ok(Self(()))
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
    std::fs::write(&dest, bytes)?;
    let upload_record = format!(
        "[File uploaded] {} → {} ({} bytes)",
        descriptor.filename,
        dest.display(),
        bytes.len()
    );
    Ok((dest, upload_record))
}

pub(in crate::services::chat::input) async fn prepare_admitted_local_attachment(
    io: &TurnIo,
    channel_id: ChannelId,
    attachments: &[AttachmentDescriptor],
    shared: &Arc<SharedData>,
    _permit: &LocalAttachmentPreparationPermit,
) -> Result<PendingUploads, Error> {
    let Some(save_dir) = channel_upload_dir(channel_id) else {
        let text = "Cannot resolve upload directory.".to_string();
        (io.upload_status)(shared, channel_id, text).await;
        return Err("cannot resolve upload directory".into());
    };

    if let Err(e) = std::fs::create_dir_all(&save_dir) {
        let text = format!("Failed to prepare upload directory: {}", e);
        (io.upload_status)(shared, channel_id, text).await;
        return Err(e.into());
    }

    let downloaded =
        tokio::time::timeout(BUNDLE_DOWNLOAD_TIMEOUT, download_all(attachments)).await??;
    let mut upload_records = Vec::new();
    for (attachment, entry) in attachments.iter().zip(downloaded) {
        let ts = chrono::Utc::now().timestamp_millis();
        let (dest, upload_record) =
            match persist_attachment(&save_dir, attachment, &entry.bytes, ts) {
                Ok(saved) => saved,
                Err(e) => {
                    let text = format!("Failed to save file: {}", e);
                    (io.upload_status)(shared, channel_id, text).await;
                    return Err(e.into());
                }
            };

        let text = format!("Saved: {}\n({} bytes)", dest.display(), entry.bytes.len());
        (io.upload_status)(shared, channel_id, text).await;
        upload_records.push(upload_record.into());
    }

    Ok(upload_records)
}

#[cfg(test)]
#[path = "attachments/attachment_tests"]
mod attachment_tests {

    #[cfg(unix)]
    async fn attachment_status_on_wire(scenario: u64) -> serde_json::Value {
        use crate::services::chat::test_fixtures::recorder::Recorder;
        let api = Recorder::start().await;
        let shared = crate::services::chat::make_shared_data_for_tests_with_storage(None);
        let channel = crate::domain::ids::ChannelId::new(74_190_100 + scenario);
        let directory = crate::services::chat::settings::channel_upload_dir(channel).unwrap();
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
        let permit = super::LocalAttachmentPreparationPermit::after_local_admission(
            crate::domain::provider::ProviderKind::Claude
                .descriptor()
                .unwrap(),
        )
        .unwrap();
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::prepare_admitted_local_attachment(
                &crate::services::chat::outbound::channel::turn_io(&api.http),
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

    use super::{AttachmentDescriptor, download::is_allowed_discord_attachment_url};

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
