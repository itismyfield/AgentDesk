use super::*;
use crate::services::chat::shared_state::TurnIo;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use poise::serenity_prelude as serenity;
use std::path::Path;

use crate::services::chat::settings::channel_upload_dir;
#[path = "attachments/download.rs"]
mod download;
pub use super::super::dispatch::AttachmentDescriptor;
#[cfg(any(test, feature = "test-support"))]
pub use download::TEST_DOWNLOADS;
pub(crate) use download::download_bounded;
pub use download::prepare_portable_attachments;
use download::{BUNDLE_DOWNLOAD_TIMEOUT, download_all};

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
    filename: &str,
    bytes: &[u8],
    timestamp_millis: i64,
) -> std::io::Result<(std::path::PathBuf, String)> {
    let safe_name = Path::new(filename)
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("uploaded_file"));
    let stamped_name = format!("{}.{}", timestamp_millis, safe_name.to_string_lossy());
    let dest = save_dir.join(stamped_name);
    std::fs::write(&dest, bytes)?;
    let upload_record = format!(
        "[File uploaded] {} → {} ({} bytes)",
        filename,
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
        let text = "파일을 저장할 곳을 찾지 못했어요. 관리자에게 알려 주세요.".into();
        (io.upload_status)(shared, channel_id, text).await;
        return Err("cannot resolve upload directory".into());
    };

    let dir = save_dir.clone();
    let created = tokio::task::spawn_blocking(move || std::fs::create_dir_all(&dir))
        .await
        .map_err(std::io::Error::other)
        .and_then(|res| res);
    if let Err(e) = created {
        let text = "저장할 폴더를 만들지 못했어요. 관리자에게 알려 주세요.".into();
        (io.upload_status)(shared, channel_id, text).await;
        return Err(e.into());
    }

    let downloaded =
        tokio::time::timeout(BUNDLE_DOWNLOAD_TIMEOUT, download_all(attachments)).await??;
    let mut upload_records = Vec::new();
    for (attachment, entry) in attachments.iter().zip(downloaded) {
        let ts = chrono::Utc::now().timestamp_millis();
        let byte_len = entry.bytes.len();
        let dir = save_dir.clone();
        let filename = attachment.filename.clone();
        let bytes = entry.bytes;
        let saved =
            tokio::task::spawn_blocking(move || persist_attachment(&dir, &filename, &bytes, ts))
                .await
                .map_err(std::io::Error::other)
                .and_then(|res| res);
        let (_, upload_record) = match saved {
            Ok(saved) => saved,
            Err(e) => {
                let text =
                    "파일을 저장하지 못했어요. 원본 파일을 새 글에 다시 첨부해 주세요.".into();
                (io.upload_status)(shared, channel_id, text).await;
                return Err(e.into());
            }
        };

        let text = format!(
            "{} 파일을 저장했어요. ({}바이트) 따로 하실 일은 없어요.",
            attachment.filename, byte_len
        );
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
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(None);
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
        let text = body["embeds"][0]["description"].as_str().unwrap();
        assert_eq!(body["embeds"][0]["title"], "첨부 파일");
        match scenario {
            0 => {
                assert!(text.contains("저장했어요"));
                assert!(
                    text.contains(&filename),
                    "filename remains in the status body"
                );
            }
            1 => assert!(text.contains("폴더를 만들지 못했어요")),
            2 => assert!(text.contains("다시 첨부해 주세요")),
            _ => unreachable!(),
        }
        body
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn attachment_saved_status_p2_allowed_mentions_keep_filename() {
        let body = attachment_status_on_wire(0).await;
        assert_eq!(body["allowed_mentions"]["parse"], serde_json::json!([]));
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

    #[cfg(unix)]
    #[test]
    fn prepare_admitted_local_attachment_offloads_disk_io_from_worker_thread() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let blocking_threads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&blocking_threads);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .build()
            .unwrap();

        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(None);
        let channel = crate::domain::ids::ChannelId::new(74_190_201);
        let url = "https://cdn.discordapp.com/attachments/7419/201/payload.bin".to_string();
        let payload = vec![0x5Au8; 4 * 1024 * 1024];
        let attachments = [AttachmentDescriptor {
            filename: "payload.bin".into(),
            url: url.clone(),
        }];
        let permit = super::LocalAttachmentPreparationPermit::after_local_admission(
            crate::domain::provider::ProviderKind::Claude
                .descriptor()
                .unwrap(),
        )
        .unwrap();
        let http = Arc::new(super::serenity::Http::new("test-token"));
        let mut io = crate::services::chat::outbound::channel::turn_io(&http);
        io.upload_status = Arc::new(|_, _, _| Box::pin(async {}));

        let (result, polls, max_poll_us, total_poll_us) = runtime.block_on(async {
            super::TEST_DOWNLOADS.with(|served| served.borrow_mut().insert(url.clone(), payload));
            let mut fut = std::pin::pin!(super::prepare_admitted_local_attachment(
                &io,
                channel,
                &attachments,
                &shared,
                &permit,
            ));
            let mut polls = 0usize;
            let mut max_poll_us = 0u128;
            let mut total_poll_us = 0u128;
            let out = std::future::poll_fn(|cx| {
                let started = std::time::Instant::now();
                let ready = fut.as_mut().poll(cx);
                let elapsed = started.elapsed().as_micros();
                polls += 1;
                max_poll_us = max_poll_us.max(elapsed);
                total_poll_us += elapsed;
                ready
            })
            .await;
            super::TEST_DOWNLOADS.with(|served| served.borrow_mut().remove(&url));
            (out, polls, max_poll_us, total_poll_us)
        });

        assert_eq!(result.expect("attachment saved").len(), 1);
        let spawned = blocking_threads.load(Ordering::SeqCst);
        eprintln!(
            "MEASURED[attachments] blocking_threads={spawned} polls={polls} max_poll_us={max_poll_us} total_poll_us={total_poll_us}"
        );
        assert!(
            spawned >= 1 && polls >= 2,
            "attachment disk I/O blocked worker thread: blocking_threads={spawned} polls={polls} max_poll_us={max_poll_us} total_poll_us={total_poll_us}"
        );
        panic!(
            "AFTER_MEASURED[attachments] blocking_threads={spawned} polls={polls} max_poll_us={max_poll_us} total_poll_us={total_poll_us}"
        );
    }
}
