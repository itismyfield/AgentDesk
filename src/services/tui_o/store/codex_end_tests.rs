use std::fs;
use std::io::ErrorKind;

use super::*;
use crate::services::tui_o::store::fault::{self, Step};

impl ChannelStore {
    fn codex_ends(&self) -> Result<Vec<CodexEnd>, String> {
        read(self.runtime_root()?, self.init.channel)
    }
}

#[test]
fn an_end_written_before_the_rename_still_reads() {
    let raw = r#""herdr_clear""#;
    let basis: EndBasis = serde_json::from_str(raw).unwrap();
    assert_eq!(basis, EndBasis::HostedClear);
    assert_eq!(serde_json::to_string(&basis).unwrap(), raw);
}

fn context(channel: u64) -> BindingContext {
    BindingContext {
        schema: 1,
        provider: "codex".into(),
        created_at: Utc::now(),
        execution_nonce: "a".repeat(32),
        tmux_session: "pane".into(),
        channel_id: Some(channel),
        owner_runtime_root: "/owner".into(),
        host: Some("host".into()),
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: Some("/codex".into()),
        first_prompt_digest: None,
        source_policy: Some("shadow".into()),
        resume_start: None,
    }
}

fn record(channel: u64, seq: u64) -> CodexEnd {
    let context = context(channel);
    let captured_at = context.created_at;
    CodexEnd {
        end_id: format!("end-{seq}"),
        channel,
        provider: "codex".into(),
        tmux_session: context.tmux_session.clone(),
        execution_nonce: context.execution_nonce.clone(),
        host: "host".into(),
        owner_runtime_root: context.owner_runtime_root.clone(),
        provider_root: "/codex".into(),
        source: SourceId {
            session_id: "s1".into(),
            path: "/codex/s1.jsonl".into(),
            dev: 1,
            ino: 2,
        },
        binding_seq: seq,
        captured_at,
        ended_at: captured_at,
        basis: EndBasis::ExplicitClear,
        context: ContextSnapshot::from(&context),
        successor: None,
    }
}

#[test]
fn corrupt_foreign_and_unknown_records_are_preserved_on_append_failure() {
    let root = tempfile::tempdir().unwrap();
    append(root.path(), &record(7, 1)).unwrap();
    let original = fs::read(path(root.path(), 7)).unwrap();
    let valid: serde_json::Value = serde_json::from_slice(&original).unwrap();
    let mut invalid = vec![b"{broken".to_vec()];
    for change in [
        "schema",
        "channel",
        "provider",
        "zero_watermark",
        "context_nonce",
        "context_host",
        "unknown_context",
        "unknown_source",
    ] {
        let mut value = valid.clone();
        match change {
            "schema" => value["schema"] = 2.into(),
            "channel" => value["records"][0]["channel"] = 8.into(),
            "provider" => value["records"][0]["provider"] = "claude".into(),
            "zero_watermark" => value["records"][0]["binding_seq"] = 0.into(),
            "context_nonce" => {
                value["records"][0]["context"]["execution_nonce"] = "b".repeat(32).into()
            }
            "context_host" => value["records"][0]["context"]["host"] = serde_json::Value::Null,
            "unknown_context" => value["records"][0]["context"]["future_field"] = true.into(),
            "unknown_source" => value["records"][0]["source"]["future_field"] = true.into(),
            _ => unreachable!(),
        }
        invalid.push(serde_json::to_vec(&value).unwrap());
    }
    invalid.push(vec![b' '; MAX_BYTES as usize + 1]);
    for bytes in invalid {
        fs::write(path(root.path(), 7), &bytes).unwrap();
        assert!(read(root.path(), 7).is_err());
        assert!(append(root.path(), &record(7, 2)).is_err());
        assert_eq!(fs::read(path(root.path(), 7)).unwrap(), bytes);
    }
}

#[test]
fn byte_limit_evicts_oldest_but_single_oversize_and_changed_id_write_nothing() {
    let root = tempfile::tempdir().unwrap();
    for seq in 1..=16 {
        let mut record = record(7, seq);
        record.context.first_prompt_digest = Some("x".repeat(900));
        append(root.path(), &record).unwrap();
    }
    let retained = read(root.path(), 7).unwrap();
    assert!(retained.len() < MAX_RECORDS);
    assert_eq!(retained.last().unwrap().binding_seq, 16);
    assert!(fs::metadata(path(root.path(), 7)).unwrap().len() <= MAX_BYTES);
    let before = fs::read(path(root.path(), 7)).unwrap();
    let last = retained.last().unwrap();
    assert_eq!(append(root.path(), last), Ok(Appended::Durable));
    assert_eq!(fs::read(path(root.path(), 7)).unwrap(), before);
    let mut changed = last.clone();
    changed.binding_seq += 1;
    assert!(append(root.path(), &changed).is_err());
    let mut oversized = record(7, 17);
    oversized.context.first_prompt_digest = Some("x".repeat(MAX_BYTES as usize));
    assert!(append(root.path(), &oversized).is_err());
    assert_eq!(fs::read(path(root.path(), 7)).unwrap(), before);
}

fn successor(end: &CodexEnd) -> SuccessorSeal {
    let mut context = end.context.clone();
    context.execution_nonce = "b".repeat(32);
    context.launch_mode = "fresh".into();
    context.expected_native_session_id = None;
    SuccessorSeal {
        execution_nonce: context.execution_nonce.clone(),
        binding_seq: end.binding_seq + 1,
        source: SourceId {
            session_id: "s2".into(),
            path: end.provider_root.join("s2.jsonl"),
            dev: 1,
            ino: 3,
        },
        context,
    }
}

#[test]
fn codex_child_clear_seals_only_a_successor_under_the_same_parent() {
    let root = tempfile::tempdir().unwrap();
    let mut end = record(7, 1);
    end.basis = EndBasis::HostedClear;
    end.context.source_policy = Some("codex_thread_writer:8".into());
    append(root.path(), &end).unwrap();
    let next = successor(&end);
    let mut foreign = next.clone();
    foreign.context.source_policy = Some("codex_thread_writer:9".into());
    assert!(seal(root.path(), 7, &end.end_id, &foreign).is_err());
    seal(root.path(), 7, &end.end_id, &next).unwrap();
    end.successor = Some(next);
    assert_eq!(read_durable(root.path(), 7).unwrap(), [end]);
}

#[test]
fn legacy_end_reopens_unsealed_and_direct_replacement_round_trips() {
    let root = tempfile::tempdir().unwrap();
    let mut end = record(7, 1);
    end.basis = EndBasis::DirectReplacement;
    append(root.path(), &end).unwrap();
    let raw: serde_json::Value =
        serde_json::from_slice(&fs::read(path(root.path(), 7)).unwrap()).unwrap();
    assert!(raw["records"][0].get("successor").is_none());
    assert_eq!(read(root.path(), 7).unwrap(), [end.clone()]);
    let seal_value = successor(&end);
    assert_eq!(
        seal(root.path(), 7, &end.end_id, &seal_value),
        Ok(Appended::Durable)
    );
    end.successor = Some(seal_value);
    assert_eq!(read(root.path(), 7).unwrap(), [end]);
}

#[test]
fn seal_cas_first_writer_wins_and_end_retry_preserves_the_seal() {
    let root = tempfile::tempdir().unwrap();
    let end = record(7, 1);
    append(root.path(), &end).unwrap();
    let first = successor(&end);
    let mut other = first.clone();
    other.execution_nonce = "c".repeat(32);
    other
        .context
        .execution_nonce
        .clone_from(&other.execution_nonce);
    let barrier = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for candidate in [&first, &other] {
            let (root, end, barrier) = (root.path(), &end, &barrier);
            handles.push(scope.spawn(move || {
                barrier.wait();
                (candidate.clone(), seal(root, 7, &end.end_id, candidate))
            }));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        results.iter().filter(|(_, result)| result.is_ok()).count(),
        1
    );
    let (winner, _) = results.iter().find(|(_, result)| result.is_ok()).unwrap();
    let (loser, _) = results.iter().find(|(_, result)| result.is_err()).unwrap();
    assert_eq!(
        read(root.path(), 7).unwrap()[0].successor.as_ref(),
        Some(winner)
    );
    let before = fs::read(path(root.path(), 7)).unwrap();
    assert!(seal(root.path(), 7, &end.end_id, loser).is_err());
    assert_eq!(append(root.path(), &end), Ok(Appended::Durable));
    assert_eq!(fs::read(path(root.path(), 7)).unwrap(), before);
}

#[test]
fn unchanged_codex_end_does_not_wake_the_writer_again() {
    use futures::FutureExt;

    let root = tempfile::tempdir().unwrap();
    let end = record(93075003, 1);
    let next = successor(&end);
    append(root.path(), &end).unwrap();
    seal(root.path(), end.channel, &end.end_id, &next).unwrap();
    let listener = super::super::wake::Listener::new(end.channel);
    read_durable(root.path(), end.channel).unwrap();
    append(root.path(), &end).unwrap();
    seal(root.path(), end.channel, &end.end_id, &next).unwrap();
    assert!(listener.notified().now_or_never().is_none());
    append(root.path(), &record(end.channel, 3)).unwrap();
    assert!(listener.notified().now_or_never().is_some());
    assert_eq!(read_durable(root.path(), end.channel).unwrap().len(), 2);
}

#[test]
fn durable_read_rejects_published_unsynced_seal_until_the_same_evidence_is_durable() {
    let root = tempfile::tempdir().unwrap();
    let mut end = record(7, 1);
    let unsealed = record(7, 3);
    let candidate = successor(&end);
    append(root.path(), &end).unwrap();
    append(root.path(), &unsealed).unwrap();
    let dir = root.path().join(DIR_NAME);
    let sync = fault::plant(&dir, Step::ReplaceDirSync, ErrorKind::Other, None);
    assert!(matches!(
        seal(root.path(), 7, &end.end_id, &candidate),
        Ok(Appended::PublishedUnsynced(_))
    ));
    end.successor = Some(candidate);
    let expected = vec![end, unsealed];
    let before = fs::read(path(root.path(), 7)).unwrap();
    assert_eq!(read(root.path(), 7).unwrap(), expected);
    for _ in 0..2 {
        assert!(read_durable(root.path(), 7).is_err());
        assert_eq!(fs::read(path(root.path(), 7)).unwrap(), before);
    }
    drop(sync);
    assert_eq!(read_durable(root.path(), 7).unwrap(), expected);
    assert_eq!(fs::read(path(root.path(), 7)).unwrap(), before);
}

#[tokio::test]
#[cfg(unix)]
async fn channel_read_uses_its_own_store_root_and_reopened_reads_keep_the_durable_boundary() {
    use crate::services::tui_o::store::tests::{enabled, sealed};

    let root = tempfile::tempdir().unwrap();
    let store = enabled(root.path());
    let era = sealed(&store, &[7]);
    let channel = store.open_channel(&era, 7).unwrap().unwrap();
    let mut end = record(7, 1);
    let candidate = successor(&end);
    append(root.path(), &end).unwrap();
    seal(root.path(), 7, &end.end_id, &candidate).unwrap();
    end.successor = Some(candidate);
    assert_eq!(channel.codex_ends().unwrap(), [end.clone()]);
    let sync = fault::plant(
        &root.path().join(DIR_NAME),
        Step::ReplaceDirSync,
        ErrorKind::Other,
        None,
    );
    assert!(channel.durable_codex_ends().await.is_err());
    let reopened = store.open_channel(&era, 7).unwrap().unwrap();
    assert_eq!(reopened.codex_ends().unwrap(), [end.clone()]);
    assert!(reopened.durable_codex_ends().await.is_err());
    drop(sync);
    assert_eq!(reopened.durable_codex_ends().await.unwrap(), [end]);
}

#[tokio::test]
#[cfg(unix)]
async fn end_records_share_channel_store_root() {
    use crate::services::tui_o::store::tests::{enabled, sealed};

    let root = tempfile::tempdir().unwrap();
    let store = enabled(root.path());
    let era = sealed(&store, &[7]);
    let mut channel = store.open_channel(&era, 7).unwrap().unwrap();
    assert_eq!(channel.runtime_root(), Ok(root.path()));
    assert_eq!(channel.codex_end_path(), Some(path(root.path(), 7)));
    let missing = Some("the store has no runtime root");
    for dir in [root.path().join("other").join("7"), "/".into()] {
        channel.dir = dir;
        assert_eq!(channel.runtime_root().err().as_deref(), missing);
        assert_eq!(channel.codex_end_path(), None);
        assert_eq!(channel.codex_ends().err().as_deref(), missing);
        assert_eq!(channel.durable_codex_ends().await.err().as_deref(), missing);
        assert_eq!(channel.durable_restart_ends().err().as_deref(), missing);
        assert_eq!(channel.clear_ends().err().as_deref(), missing);
    }
}

#[test]
fn stale_seal_never_recreates_missing_or_evicted_end() {
    let root = tempfile::tempdir().unwrap();
    let end = record(7, 1);
    let candidate = successor(&end);
    assert!(seal(root.path(), 7, &end.end_id, &candidate).is_err());
    assert!(!root.path().join(DIR_NAME).exists());
    for seq in 1..=17 {
        append(root.path(), &record(7, seq)).unwrap();
    }
    let before = fs::read(path(root.path(), 7)).unwrap();
    assert!(seal(root.path(), 7, &end.end_id, &candidate).is_err());
    assert_eq!(fs::read(path(root.path(), 7)).unwrap(), before);
    assert!(
        read(root.path(), 7)
            .unwrap()
            .iter()
            .all(|end| end.successor.is_none())
    );
}

#[test]
fn seal_rejects_foreign_resume_old_watermark_and_oversized_evidence_without_writing() {
    let root = tempfile::tempdir().unwrap();
    let end = record(7, 1);
    append(root.path(), &end).unwrap();
    let before = fs::read(path(root.path(), 7)).unwrap();
    for field in [
        "nonce",
        "watermark",
        "channel",
        "pane",
        "host",
        "owner",
        "context_nonce",
        "resume",
        "expected_native_id",
        "source_policy",
        "provider_root",
        "source_root",
        "oversized",
    ] {
        let mut candidate = successor(&end);
        match field {
            "nonce" => {
                candidate.execution_nonce.clone_from(&end.execution_nonce);
                candidate
                    .context
                    .execution_nonce
                    .clone_from(&end.execution_nonce);
            }
            "watermark" => candidate.binding_seq = end.binding_seq,
            "channel" => candidate.context.channel_id = Some(8),
            "pane" => candidate.context.tmux_session = "other".into(),
            "host" => candidate.context.host = Some("other".into()),
            "owner" => candidate.context.owner_runtime_root = "/other".into(),
            "context_nonce" => candidate.context.execution_nonce = "c".repeat(32),
            "resume" => candidate.context.launch_mode = "resume".into(),
            "expected_native_id" => {
                candidate.context.expected_native_session_id = Some("s2".into())
            }
            "source_policy" => candidate.context.source_policy = Some("verified".into()),
            "provider_root" => candidate.context.provider_root = None,
            "source_root" => candidate.source.path = "/foreign/s2.jsonl".into(),
            "oversized" => {
                candidate.context.first_prompt_digest = Some("x".repeat(MAX_BYTES as usize))
            }
            _ => unreachable!(),
        }
        assert!(
            seal(root.path(), 7, &end.end_id, &candidate).is_err(),
            "{field}"
        );
        assert_eq!(fs::read(path(root.path(), 7)).unwrap(), before, "{field}");
    }
}

#[test]
fn concurrent_panes_keep_both_append_and_seal_updates_in_the_shared_channel() {
    let root = tempfile::tempdir().unwrap();
    std::thread::scope(|scope| {
        for seq in 1..=4 {
            let root = root.path();
            scope.spawn(move || {
                let mut end = record(7, seq * 2);
                end.tmux_session = format!("pane-{seq}");
                end.context.tmux_session.clone_from(&end.tmux_session);
                let candidate = successor(&end);
                append(root, &end).unwrap();
                assert_eq!(
                    seal(root, 7, &end.end_id, &candidate),
                    Ok(Appended::Durable)
                );
            });
        }
    });
    let records = read(root.path(), 7).unwrap();
    assert_eq!(records.len(), 4);
    assert!(records.iter().all(|end| end.successor.is_some()));
}

#[test]
fn seal_byte_cap_evicts_only_older_records_and_never_reports_its_target_evicted() {
    let root = tempfile::tempdir().unwrap();
    let mut ends = (1..=3).map(|seq| record(7, seq)).collect::<Vec<_>>();
    ends[0].context.first_prompt_digest = Some(String::new());
    let padding = MAX_BYTES as usize - encode(&ends).unwrap().len() - 1;
    ends[0].context.first_prompt_digest = Some("x".repeat(padding));
    for end in &ends {
        append(root.path(), end).unwrap();
    }
    let before = fs::read(path(root.path(), 7)).unwrap();
    assert_eq!(before.len(), MAX_BYTES as usize - 1);
    let mut oldest_successor = successor(&ends[0]);
    oldest_successor.context.first_prompt_digest = None;
    let mut single = ends[0].clone();
    single.successor = Some(oldest_successor.clone());
    assert!(encode(&[single]).unwrap().len() < MAX_BYTES as usize);
    assert!(seal(root.path(), 7, &ends[0].end_id, &oldest_successor).is_err());
    assert_eq!(fs::read(path(root.path(), 7)).unwrap(), before);
    let newest_successor = successor(&ends[2]);
    assert_eq!(
        seal(root.path(), 7, &ends[2].end_id, &newest_successor),
        Ok(Appended::Durable)
    );
    let records = read(root.path(), 7).unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].end_id, ends[1].end_id);
    assert_eq!(records[1].successor.as_ref(), Some(&newest_successor));
    assert!(fs::metadata(path(root.path(), 7)).unwrap().len() <= MAX_BYTES);
}
