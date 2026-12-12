//! Boot custody contracts, driven through the boot reaper wrapper and read back
//! from the custody directory on disk.

use super::boot_custody::CUT_BEFORE_COPY;
use super::boot_reaper::{BootReapOnce, BootReapReport, reap_inflight_rows_at_boot_with_guard};
use super::nondestructive_loader_tests::{CLAUDE, Env, G, STALE, row};
use super::*;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;

const PANE: &str = "AgentDesk-claude-custody";

/// An owner-1 ExternalInput row whose turn starts at `offset` in `transcript`.
fn tui_direct_row(channel_id: u64, transcript: &Path, offset: u64) -> InflightTurnState {
    let mut state = row(channel_id, Some(PANE));
    (state.request_owner_user_id, state.turn_source) = (1, TurnSource::ExternalInput);
    state.output_path = Some(transcript.display().to_string());
    state.turn_start_offset = Some(offset);
    state.external_turn_id = Some(format!("turn-{channel_id}"));
    state
}

/// Writes `prior` then `turn` and returns the path and the turn's start offset.
fn transcript(env: &Env, name: &str, prior: &str, turn: &str) -> (PathBuf, u64) {
    let path = env.dir().with_file_name(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, format!("{prior}{turn}")).unwrap();
    (path, prior.len() as u64)
}

async fn boot() -> BootReapReport {
    reap_inflight_rows_at_boot_with_guard(&BootReapOnce::default(), &CLAUDE, None).await
}

fn custody_root(env: &Env) -> PathBuf {
    env.dir().with_file_name("discord_custody").join("claude")
}

/// Every file under `dir`, recursively, with its bytes.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(tree(&path));
        } else {
            files.insert(path.clone(), fs::read(&path).unwrap());
        }
    }
    files
}

/// Each episode directory, keyed by the channel its marker names.
fn episodes(env: &Env) -> BTreeMap<u64, PathBuf> {
    let dirs = fs::read_dir(custody_root(env))
        .into_iter()
        .flatten()
        .flatten();
    let channel = |dir: &Path| {
        let marker = ["episode.json", "manifest.json"].map(|name| fs::read(dir.join(name)));
        let marker: serde_json::Value =
            serde_json::from_slice(marker.iter().flatten().next()?).ok()?;
        marker["episode"]["channel_id"].as_u64()
    };
    dirs.filter_map(|dir| Some((channel(&dir.path())?, dir.path())))
        .collect()
}

/// Every manifest entry of an episode with the directory its copy lives in, oldest first.
fn entries(episode: &Path) -> Vec<(PathBuf, serde_json::Value)> {
    let manifests = tree(episode).into_iter();
    let manifests = manifests.filter(|(path, _)| path.ends_with("manifest.json"));
    manifests
        .flat_map(|(path, bytes)| {
            let manifest: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let dir = path.parent().unwrap().to_path_buf();
            let entries = manifest["entries"].as_array().cloned().unwrap_or_default();
            entries.into_iter().map(move |entry| (dir.clone(), entry))
        })
        .collect()
}

fn entry(episode: &Path, kind: &str) -> Option<serde_json::Value> {
    let entries = entries(episode).into_iter();
    entries
        .map(|(_, entry)| entry)
        .find(|entry| entry["kind"] == kind)
}

/// Bytes of every copy the `kind` entries made, concatenated oldest first.
fn copy_of(episode: &Path, kind: &str) -> Option<Vec<u8>> {
    let copies = entries(episode)
        .into_iter()
        .filter(|(_, entry)| entry["kind"] == kind);
    let copies: Vec<Vec<u8>> = copies
        .filter_map(|(dir, entry)| fs::read(dir.join(entry["copy"].as_str()?)).ok())
        .collect();
    (!copies.is_empty()).then(|| copies.concat())
}

fn append(path: &Path, bytes: &str) {
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(bytes.as_bytes()).unwrap();
}

// Contract: a live-pane TUI-direct row the reaper unlinks leaves its bytes, its
// transcript turn and a manifest in custody first.
#[tokio::test]
async fn reaped_live_pane_tui_direct_row_leaves_a_custody_copy() {
    let env = Env::new();
    set_test_tmux_alive_override(Some(&[PANE]));
    let (out, offset) = transcript(&env, "reaped.jsonl", "{\"prior\":1}\n", "{\"turn\":2}\n");
    let mut state = tui_direct_row(5_997_001, &out, offset);
    state.set_restart_mode(InflightRestartMode::DrainRestart);
    (state.born_generation, state.restart_generation) = (G - 3, Some(G - 2));
    let path = env.seed(&state, 0);
    let bytes = fs::read(&path).unwrap();

    let report = boot().await;
    assert_eq!(
        (report.reaped_stale, path.exists()),
        (1, false),
        "{report:?}"
    );
    let episodes = episodes(&env);
    let episode = episodes
        .get(&5_997_001)
        .expect("custody marker for the reaped row");
    assert_eq!(copy_of(episode, "row"), Some(bytes));
    assert_eq!(
        copy_of(episode, "transcript"),
        Some(b"{\"turn\":2}\n".to_vec())
    );
    let source = entry(episode, "transcript").unwrap();
    let size = fs::metadata(&out).unwrap().len();
    assert_eq!(
        (source["offset"].as_u64(), source["size"].as_u64()),
        (Some(offset), Some(size))
    );
}

// Contract: a boot that finds nothing new adds nothing, and output appended after an
// earlier copy is preserved before a later boot reaps the row.
#[tokio::test]
async fn a_later_boot_preserves_output_appended_since_the_last_copy() {
    let env = Env::new();
    set_test_tmux_alive_override(Some(&[PANE]));
    let (out, offset) = transcript(&env, "grow.jsonl", "old\n", "turn\n");
    let mut state = tui_direct_row(5_997_021, &out, offset);
    state.set_restart_mode(InflightRestartMode::DrainRestart);
    (state.born_generation, state.restart_generation) = (G - 3, Some(G - 1));
    let path = env.seed(&state, 0);
    assert_eq!(boot().await.kept, 1);
    let first = tree(&custody_root(&env));
    assert!(!first.is_empty());
    assert_eq!(boot().await.kept, 1);
    assert_eq!(tree(&custody_root(&env)), first);

    append(&out, "later\n");
    crate::services::discord::runtime_store::set_process_generation_for_tests(Some(G + 1));
    let report = boot().await;
    assert_eq!(
        (report.reaped_stale, path.exists()),
        (1, false),
        "{report:?}"
    );
    let episodes = episodes(&env);
    assert_eq!(episodes.len(), 1);
    assert_eq!(
        copy_of(&episodes[&5_997_021], "transcript"),
        Some(b"turn\nlater\n".to_vec())
    );
}

// Contract: a transcript cut short between the stat and the copy is recorded as an
// incomplete copy, and the next boot copies the turn again instead of treating it as held.
#[tokio::test]
async fn a_transcript_cut_short_during_the_copy_is_recorded_incomplete_and_retried() {
    let env = Env::new();
    let (out, offset) = transcript(&env, "cut.jsonl", "old\n", "turn body\n");
    env.seed(&tui_direct_row(5_997_041, &out, offset), 0);
    *CUT_BEFORE_COPY.lock().unwrap() = Some((out.clone(), offset + 4));
    boot().await;
    *CUT_BEFORE_COPY.lock().unwrap() = None;
    let episode = episodes(&env)[&5_997_041].clone();
    let segment = entry(&episode, "transcript").unwrap();
    assert!(
        segment["copy"].is_null() && segment["error"].is_string(),
        "{segment}"
    );

    fs::write(&out, "old\nturn body\n").unwrap();
    boot().await;
    assert_eq!(
        copy_of(&episode, "transcript"),
        Some(b"turn body\n".to_vec())
    );
}

#[tokio::test]
async fn n1a_boot_custody_copy_precedes_retirement_without_delivery_completion() {
    let env = Env::new();
    let (out, offset) = transcript(&env, "n1a-custody.jsonl", "prior\n", "unposted\n");
    let channel = 63250301;
    let mut state = tui_direct_row(channel, &out, offset);
    state.set_restart_mode(InflightRestartMode::DrainRestart);
    state.restart_generation = Some(G - 1);
    let path = env.seed(&state, 0);
    boot().await;
    assert!(
        path.exists(),
        "normal reaper preserves the replacement handoff"
    );
    let episode = episodes(&env)
        .remove(&channel)
        .expect("real boot custody copy");
    let copied = copy_of(&episode, "row").expect("custody preserves row bytes");
    let held: InflightTurnState = serde_json::from_slice(&copied).unwrap();
    assert!(!held.terminal_delivery_committed);
    let retired =
        crate::services::discord::tui_direct_pending_start::turn_retirement::retire_channel(
            &CLAUDE, channel,
        )
        .unwrap();
    assert!(
        !path.exists(),
        "mode retirement follows custody and the normal reaper"
    );
    assert!(!retired.retry_pending);
    assert_eq!(copy_of(&episode, "row"), Some(copied));
    assert!(load_inflight_state(&CLAUDE, channel).is_none());
    assert!(
        crate::services::discord::tui_direct_abort_marker::load_commit_tombstones(
            "claude", channel
        )
        .is_empty()
    );
    assert!(!crate::services::tui_o::turn_mode::transcript_turns(
        channel
    ));
}

/// A kept TUI-direct row whose turn custody copies on every boot that finds something new.
fn kept_row(env: &Env, channel_id: u64) -> Vec<u8> {
    set_test_tmux_alive_override(Some(&[PANE]));
    let (out, offset) = transcript(env, &format!("{channel_id}.jsonl"), "old\n", "turn\n");
    let mut state = tui_direct_row(channel_id, &out, offset);
    state.set_restart_mode(InflightRestartMode::DrainRestart);
    (state.born_generation, state.restart_generation) = (G - 3, Some(G - 1));
    fs::read(env.seed(&state, 0)).unwrap()
}

fn manifest(episode: &Path, rev: &str) -> serde_json::Value {
    serde_json::from_slice(&fs::read(episode.join(rev).join("manifest.json")).unwrap()).unwrap()
}

// Contract: copies whose directory flush failed are recorded as not copied, so the next boot
// that still finds the row copies the same bytes again.
#[tokio::test]
async fn custody_flush_failure_is_recopied_by_the_next_boot() {
    use crate::services::discord::runtime_store::PARENT_DIR_FSYNC_FLUSHES;
    use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
    if !PARENT_DIR_FSYNC_FLUSHES {
        return; // no directory flush to observe; `windows_contract` covers this platform
    }
    let env = Env::new();
    let bytes = kept_row(&env, 5_997_102);
    {
        let plan = Plan {
            fail: vec![Step::ParentSync],
            ..Plan::default()
        };
        let _failing = Watch::new(&custody_root(&env), plan);
        assert_eq!(boot().await.kept, 1);
    }
    let episode = episodes(&env)[&5_997_102].clone();
    let first = manifest(&episode, "rev-0000");
    assert_eq!(first["complete"], false);
    for entry in first["entries"].as_array().unwrap() {
        assert!(entry["copy"].is_null(), "{entry}");
        let error = entry["error"].as_str().unwrap_or_default();
        assert!(error.contains("custody directory sync failed"), "{entry}");
    }

    assert_eq!(boot().await.kept, 1);
    let second = manifest(&episode, "rev-0001");
    assert_eq!(second["complete"], true, "{second}");
    let row = second["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["kind"] == "row")
        .cloned()
        .expect("the row is copied again");
    let digest = crate::services::discord::inflight::removal::boot_custody::sha(&bytes);
    assert_eq!(row["sha256"].as_str(), Some(digest.as_str()));
    assert_eq!(copy_of(&episode, "row"), Some(bytes));
}

// Contract: a transcript whose dev a reboot renumbered is the file the last copy holds, so a boot
// adds nothing; a new inode at that path is copied again, flagged changed, and supersedes it.
#[cfg(unix)]
#[tokio::test]
async fn a_renumbered_transcript_is_not_recopied_but_a_replaced_one_is() {
    use crate::services::tui_o::shadow::capture::renumber;
    let env = Env::new();
    set_test_tmux_alive_override(Some(&[PANE]));
    let (out, offset) = transcript(&env, "renumbered.jsonl", "old\n", "turn\n");
    let mut state = tui_direct_row(5_997_111, &out, offset);
    state.set_restart_mode(InflightRestartMode::DrainRestart);
    (state.born_generation, state.restart_generation) = (G - 3, Some(G - 1));
    env.seed(&state, 0);
    assert_eq!(boot().await.kept, 1);
    let first = tree(&custody_root(&env));
    assert!(!first.is_empty());

    let reboot = renumber::shift(&out, 1 << 40);
    assert_eq!(boot().await.kept, 1);
    assert_eq!(tree(&custody_root(&env)), first, "a renumbered dev");
    drop(reboot);

    let aside = out.with_extension("aside");
    fs::rename(&out, &aside).unwrap();
    fs::copy(&aside, &out).unwrap();
    assert_eq!(boot().await.kept, 1);
    let (_, last) = entries(&episodes(&env)[&5_997_111]).pop().unwrap();
    assert_eq!(last["source_changed"], true, "a new inode: {last}");
    assert!(last["supersedes"].is_array(), "{last}");
    assert_eq!(
        copy_of(&episodes(&env)[&5_997_111], "transcript"),
        Some(b"turn\nturn\n".to_vec())
    );
}

// Contract: boot custody keeps a refused attempt only while no attempt delivered its message,
// whether the delivery executed into the passive list or is a confirmed membership still running.
#[cfg(unix)]
#[test]
fn boot_custody_skips_a_refused_attempt_whose_message_was_delivered() {
    use crate::services::tui_input::human_frame::history::v2::native::{self, Disposition};
    use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
    use sha2::{Digest, Sha256};
    const INPUT_NOT_SENT: &str = "⚠️ 이 턴의 입력이 전달되지 않았습니다.";

    let env = Env::new();
    let root = env.dir().parent().unwrap().to_path_buf();
    let (ns, channel) = ("native-fixture", 81_505_000);
    let mut frames: Vec<serde_json::Value> = Vec::new();
    for (message, step) in [(1, "no"), (1, "ran"), (2, "no"), (2, "member"), (3, "no")] {
        let path = root.join(format!("history-{step}-{message}.json"));
        let target =
            serde_json::json!({"host":"herdr","owner":"fixture-pane","execution_nonce":path});
        let primary = step != "ran";
        let f = Fixture::at_message(path.clone(), channel, channel + message, primary, target);
        let h = &f.history;
        match step {
            "no" => h.native_not_sent_blocking(ns, &f.ticket).unwrap(),
            "ran" => {
                let outcome = Fixture::outcome(Disposition::Executed);
                assert!(h.record_native_outcome(ns, &f.ticket, &outcome).unwrap());
                assert!(h.ack_native_cleanup(ns, &f.ticket, &outcome).unwrap());
                let identity = &f.ticket.key["identity"];
                h.project(&serde_json::json!({"namespace":ns,"head_injection":null,
                    "retained_inputs":[],"terminal_identities":[{"identity":identity}]}))
                    .unwrap();
            }
            _ => {
                h.note_native_any_key(ns, &f.ticket).unwrap();
                let hash = format!("{:x}", Sha256::digest("한국어 원본 입력".as_bytes()));
                let views = h.native_classification_registrations().unwrap();
                let stamp = native::registrations_fingerprint(&views).unwrap();
                let receipt = ("user", "row", (0, 4), 4, hash.as_str());
                h.try_native_receipt(ns, &f.ticket, receipt, &stamp)
                    .unwrap();
            }
        }
        frames.push(serde_json::from_slice(&fs::read(path).unwrap()).unwrap());
    }
    let mut merged = frames[0].clone();
    for frame in &frames[1..] {
        for list in ["live", "planned", "passive"] {
            let extra = frame[list].as_array().cloned().unwrap_or_default();
            merged[list].as_array_mut().unwrap().extend(extra);
        }
    }
    fs::write(root.join("injected_frames.json"), merged.to_string()).unwrap();

    fs::remove_file(root.join("history-ran-1.jsonl")).unwrap();
    super::boot_custody::preserve_native_before_boot_reap(&root, &CLAUDE).unwrap();
    let custody = root.join("discord_custody/claude");
    let mut warned: Vec<_> = super::custody_notice::notices(&custody, &CLAUDE)
        .into_iter()
        .filter(|notice| notice.text.starts_with(INPUT_NOT_SENT))
        .map(|notice| {
            let marker = fs::read(notice.dir.join("episode.json")).unwrap();
            let marker: serde_json::Value = serde_json::from_slice(&marker).unwrap();
            marker["episode"]["anchor_id"].as_u64()
        })
        .collect();
    warned.sort_unstable();
    assert_eq!(warned, [Some(channel + 3)]);
}

/// Writes a pending-start record for `provider` and returns its bytes.
fn pending_start(provider: &str, channel_id: u64, source: Option<(&Path, u64)>) -> Vec<u8> {
    let root = crate::services::discord::runtime_store::tui_direct_pending_start_root().unwrap();
    let record = serde_json::json!({
        "provider": provider, "channel_id": channel_id, "tmux_session_name": PANE,
        "prompt_text": "queued", "anchor_message_id": channel_id + 1,
        "lease_relay_owner": "watcher", "lease_turn_id": format!("turn-{channel_id}"),
        "generation": G, "created_at_ms": 1, "observed_at_ms": 1, "captured_source": source,
    });
    let bytes = serde_json::to_vec_pretty(&record).unwrap();
    fs::create_dir_all(&root).unwrap();
    let name = format!("{provider}_{channel_id}_{}.json", channel_id + 1);
    fs::write(root.join(name), &bytes).unwrap();
    bytes
}

// Contract: every owner-1 ExternalInput row, whatever its relay owner, and every
// pending-start record of the provider keep their transcript turn; other rows keep bytes only.
#[tokio::test]
async fn custody_copies_every_tui_direct_turn_and_only_the_bytes_of_other_rows() {
    let env = Env::new();
    let (out, offset) = transcript(&env, "sbr.jsonl", "old\n", "sbr turn\n");
    let mut session_bound = tui_direct_row(5_997_011, &out, offset);
    session_bound.set_relay_owner_kind(RelayOwnerKind::SessionBoundRelay);
    let missing = env.dir().with_file_name("missing.jsonl");
    let unowned = tui_direct_row(5_997_012, &missing, 0);
    let mut managed = row(5_997_013, None);
    managed.output_path = Some(out.display().to_string());
    for state in [&session_bound, &unowned, &managed] {
        env.seed(state, 0);
    }
    let (queued, queued_offset) = transcript(&env, "queued.jsonl", "old\n", "queued turn\n");
    let record = pending_start("claude", 5_997_014, Some((&queued, queued_offset)));
    pending_start("codex", 5_997_015, Some((&queued, queued_offset)));

    boot().await;
    let episodes = episodes(&env);
    let channels: Vec<u64> = episodes.keys().copied().collect();
    assert_eq!(channels, [5_997_011, 5_997_012, 5_997_013, 5_997_014]);
    let sbr = &episodes[&5_997_011];
    assert_eq!(copy_of(sbr, "transcript"), Some(b"sbr turn\n".to_vec()));
    let unowned = &episodes[&5_997_012];
    let lost = entry(unowned, "transcript").expect("a missing transcript is still recorded");
    assert!(
        lost["copy"].is_null() && lost["error"].is_string(),
        "{lost}"
    );
    assert!(copy_of(unowned, "row").is_some());
    let managed = &episodes[&5_997_013];
    assert!(copy_of(managed, "row").is_some() && entry(managed, "transcript").is_none());
    let pending = &episodes[&5_997_014];
    assert_eq!(copy_of(pending, "pending_start"), Some(record));
    assert_eq!(
        copy_of(pending, "transcript"),
        Some(b"queued turn\n".to_vec())
    );
}

// Contract: the copies and the directories holding them are flushed before the manifest that
// vouches for them is published.
#[tokio::test]
async fn custody_copies_precede_manifest_publication() {
    use crate::services::discord::runtime_store::PARENT_DIR_FSYNC_FLUSHES;
    use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
    if !PARENT_DIR_FSYNC_FLUSHES {
        return; // no directory flush to observe; `windows_contract` covers this platform
    }
    let env = Env::new();
    kept_row(&env, 5_997_101);
    let watch = Watch::new(env.dir().parent().unwrap(), Plan::default());
    assert_eq!(boot().await.kept, 1);
    let episode = episodes(&env)[&5_997_101].clone();
    let target = episode.join("rev-0000").join("manifest.json");
    let syncs: Vec<Option<String>> = watch
        .events()
        .into_iter()
        .filter(|event| event.target == target && event.step == Step::ParentSync && event.ok)
        .map(|event| event.target_bytes)
        .collect();
    assert_eq!(syncs.len(), 2, "{syncs:?}");
    assert!(
        syncs[0].is_none(),
        "copies flushed before the manifest exists"
    );
    assert!(
        syncs[1]
            .as_deref()
            .is_some_and(|m| m.contains("\"complete\":true"))
    );
    let ancestors = watch.flushed(Step::Ancestors);
    for dir in [episode.clone(), custody_root(&env)] {
        assert!(ancestors.contains(&dir), "{} not flushed", dir.display());
    }
    assert_eq!(manifest(&episode, "rev-0000")["complete"], true);
}

#[cfg(unix)]
#[tokio::test]
async fn recorded_acp_boot_preserves_only_matching_execution() {
    use super::boot_reaper::recorded_recovery::test_rows;
    use crate::db::dispatched_sessions::hosted_execution::test_support::TOKEN;
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, HostedExecution, HostedLocation, HostedOwner, HostedState, ProcessStamp,
        SourceRef,
    };
    use crate::services::agy_acp::relay::{Header, Relay};
    const AGY: ProviderKind = ProviderKind::Antigravity;
    let env = Env::new();
    let _hosts = crate::config::session_hosts::force_for_test(Some("node"), &[]);
    let runtime = crate::config::runtime_root().unwrap().display().to_string();
    let relays = env.dir().with_file_name("relays");
    fs::create_dir_all(&relays).unwrap();
    let recorded = |channel: u64, journal_of_other_execution: bool| {
        let nonce = uuid::Uuid::new_v4();
        let mut header = Header::new(channel, nonce, "cfg".into());
        header.owner_node = Some("node".into());
        let log_id = header.log_id;
        if journal_of_other_execution {
            header.log_id = uuid::Uuid::new_v4();
        }
        let dir = relays.join(nonce.to_string());
        drop(Relay::create(&dir, header).unwrap());
        let owner = HostedOwner {
            provider: AGY.as_str().into(),
            discord_token_hash: TOKEN.into(),
            channel_id: channel.to_string(),
            logical_key: format!("agy-{channel}"),
            owner_node: "node".into(),
            runtime_root: runtime.clone(),
        };
        let source = SourceRef {
            runtime_root: runtime.clone(),
            channel: channel.to_string(),
            provider: AGY.as_str().into(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: nonce.to_string(),
            initial_source: Some(format!("{log_id}:{}", dir.display())),
            baseline_event_seq: None,
        };
        let mut record = HostedExecution::pending(owner, nonce.to_string(), source);
        record.state = HostedState::Bound;
        record.location = Some(HostedLocation {
            host: "herdr".into(),
            execution_node: "node".into(),
            endpoint_config_key: "default".into(),
            socket_addr: "/fixture-herdr.sock".into(),
            named_session: "fixture".into(),
            pane_id: "pane".into(),
        });
        let process = ProcessStamp {
            pid: 7,
            start: "start".into(),
        };
        record.expected = Some(ExpectedExecution {
            binding_provider: AGY.as_str().into(),
            binding_nonce: nonce.to_string(),
            root: process.clone(),
            provider_process: process,
            provenance: "fixture".into(),
        });
        let identity = [AGY.as_str(), "discord_channel", TOKEN, &channel.to_string()]
            .map(|column| Some(column.to_owned()));
        (nonce.to_string(), (identity, serde_json::json!(record)))
    };
    let (matching, other) = (5_997_301, 5_997_302);
    let (matching_nonce, matching_row) = recorded(matching, false);
    let (other_nonce, other_row) = recorded(other, true);
    test_rows::install(Ok(vec![matching_row, other_row]));
    let state = |channel_id: u64, nonce: Option<&str>, generation: Option<u64>, owed: bool| {
        let mut state = row(channel_id, None);
        state.provider = AGY.as_str().into();
        state.hosted_execution_nonce = nonce.map(str::to_owned);
        state.restart_generation = generation;
        if owed {
            state.input_origin_ids = vec![format!("origin-{channel_id}")];
        }
        state
    };
    let seed = |env: &Env, state: &InflightTurnState, age: i64| {
        let path = inflight_state_path(&env.dir(), &AGY, state.channel_id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        super::super::stale_read_test_support::rewrite(&path, state, age);
        path
    };
    let unmarked = |path: &Path| {
        let row: InflightTurnState = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        row.terminal_receipt.is_none()
    };
    let owed = state(matching, Some(&matching_nonce), None, true);
    let kept = seed(&env, &owed, STALE);
    let foreign_log = seed(&env, &state(other, Some(&other_nonce), None, false), STALE);
    let print_row = seed(&env, &state(5_997_303, None, None, false), STALE);

    let report = reap_inflight_rows_at_boot_with_guard(&BootReapOnce::default(), &AGY, None).await;
    assert_eq!((report.kept, report.reaped_stale), (1, 2), "{report:?}");
    assert!(
        kept.exists() && unmarked(&kept),
        "the recorded execution's row survives the boot reaper without a failed receipt"
    );
    assert!(!foreign_log.exists() && !print_row.exists());

    let old_generation = state(matching, Some(&matching_nonce), Some(G - 2), true);
    seed(&env, &old_generation, 0);
    assert_eq!(
        invalidate_stale_generation_in_root(&env.dir(), &AGY, G),
        Vec::new()
    );
    assert!(
        kept.exists() && unmarked(&kept),
        "generation invalidation keeps it unmarked too"
    );
    let restore = super::boot_reaper::recorded_recovery::without_recorded;
    assert!(
        restore(vec![old_generation.clone()]).is_empty(),
        "the general restore is not handed the recorded execution"
    );
    seed(
        &env,
        &state(matching, Some(&other_nonce), Some(G - 2), false),
        0,
    );
    assert_eq!(
        invalidate_stale_generation_in_root(&env.dir(), &AGY, G),
        vec![(matching, Some(G - 2))],
        "another execution on the same channel keeps the existing verdict"
    );

    drop(env);
    let env = Env::new();
    test_rows::install(Err("sessions unavailable".into()));
    let held = seed(&env, &old_generation, 0);
    let report = reap_inflight_rows_at_boot_with_guard(&BootReapOnce::default(), &AGY, None).await;
    assert_eq!(report.incomplete, 1, "{report:?}");
    assert_eq!(
        invalidate_stale_generation_in_root(&env.dir(), &AGY, G),
        Vec::new()
    );
    assert!(
        held.exists() && unmarked(&held),
        "a failed discovery holds the row at both boundaries"
    );
    assert!(restore(vec![old_generation]).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn corrupt_canonical_journal_preserves_matching_stale_inflight() {
    use super::boot_reaper::recorded_recovery::{RecordedVerdict, verdict};
    let env = Env::new();
    let provider = ProviderKind::Antigravity;
    let channel = 5_997_304;
    let seed = |channel| {
        let mut state = row(channel, None);
        state.provider = provider.as_str().into();
        let path = inflight_state_path(&env.dir(), &provider, channel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        super::super::stale_read_test_support::rewrite(&path, &state, STALE);
        (state, path)
    };
    let (state, path) = seed(channel);
    let (_, other) = seed(channel + 1);
    let journal = crate::config::runtime_root().unwrap().join(format!(
        "o_store/{channel}/agy-delivery/{}.json",
        state.effective_finalizer_turn_id()
    ));
    fs::create_dir_all(journal.parent().unwrap()).unwrap();
    let truncated = br#"{"version":2,"key":"#;
    fs::write(&journal, truncated).unwrap();
    let original = fs::read(&path).unwrap();
    let report =
        reap_inflight_rows_at_boot_with_guard(&BootReapOnce::default(), &provider, None).await;
    assert_eq!(
        verdict(&env.dir(), &provider, &state),
        RecordedVerdict::Hold
    );
    assert_eq!(
        (report.incomplete, report.reaped_stale),
        (1, 1),
        "{report:?}"
    );
    assert_eq!(fs::read(path).unwrap(), original);
    assert!(!other.exists());
    assert!(recorded_journals().is_empty());
    assert!(!journal_work());
    assert_eq!(fs::read(journal).unwrap(), truncated);
}
