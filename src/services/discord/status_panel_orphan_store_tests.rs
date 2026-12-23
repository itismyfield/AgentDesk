use super::*;
use std::path::PathBuf;

impl StatusPanelOrphanEntry {
    fn pending_bind(id: u64, turn_identity: Option<InflightTurnIdentity>) -> Self {
        Self {
            id,
            kind: StatusPanelOrphanKind::PendingBind,
            turn_identity,
            pending_bind_drain_cycles: 0,
            subagent: None,
        }
    }
}

fn enqueue_pending_bind_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
    turn_identity: Option<InflightTurnIdentity>,
) {
    let _ = upsert_entry_in_root(
        root,
        provider,
        token_hash,
        channel_id,
        StatusPanelOrphanEntry::pending_bind(panel_msg_id, turn_identity),
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum PendingBindOwnedRemovalOutcome {
    OwnershipMismatch,
    OwnedRecordRemoved,
    OwnedRecordMissing,
}

fn ensure_pending_bind_protection_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
    identity: &InflightTurnIdentity,
) {
    let _store_guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = load_channel_in_root(root, provider, token_hash, channel_id);
    if entries.iter().any(|entry| entry.id == panel_msg_id) {
        return;
    }
    entries.push(StatusPanelOrphanEntry::pending_bind(
        panel_msg_id,
        Some(identity.clone()),
    ));
    save_channel_in_root(root, provider, token_hash, channel_id, &entries);
}

fn remove_pending_bind_if_owned_in_root(
    root: &Path,
    inflight_root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
    identity: &InflightTurnIdentity,
) -> PendingBindOwnedRemovalOutcome {
    let inflight_path = crate::services::discord::inflight::inflight_state_path(
        inflight_root,
        provider,
        channel_id,
    );
    let Ok(_inflight_guard) =
        crate::services::discord::inflight::lock_inflight_state_path(&inflight_path)
    else {
        ensure_pending_bind_protection_in_root(
            root,
            provider,
            token_hash,
            channel_id,
            panel_msg_id,
            identity,
        );
        return PendingBindOwnedRemovalOutcome::OwnershipMismatch;
    };
    let Some(inflight) = fs::read_to_string(&inflight_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<InflightTurnState>(&raw).ok())
    else {
        ensure_pending_bind_protection_in_root(
            root,
            provider,
            token_hash,
            channel_id,
            panel_msg_id,
            identity,
        );
        return PendingBindOwnedRemovalOutcome::OwnershipMismatch;
    };
    if !identity.matches_state(&inflight) || inflight.status_message_id != Some(panel_msg_id) {
        ensure_pending_bind_protection_in_root(
            root,
            provider,
            token_hash,
            channel_id,
            panel_msg_id,
            identity,
        );
        return PendingBindOwnedRemovalOutcome::OwnershipMismatch;
    }

    let _store_guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = load_channel_in_root(root, provider, token_hash, channel_id);
    let before = entries.len();
    entries.retain(|entry| !(entry.id == panel_msg_id && entry.is_pending_bind()));
    if entries.len() == before {
        return PendingBindOwnedRemovalOutcome::OwnedRecordMissing;
    }
    save_channel_in_root(root, provider, token_hash, channel_id, &entries);
    PendingBindOwnedRemovalOutcome::OwnedRecordRemoved
}

/// Like `remove_pending_bind_if_owned_in_root`, but `Removed`/`Missing` only on a proven
/// store state, and a mismatch never writes delete protection for the panel.
fn remove_pending_bind_if_owned_checked_in_root(
    root: &Path,
    inflight_root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
    identity: &InflightTurnIdentity,
) -> Result<PendingBindOwnedRemovalOutcome, PendingBindCheckError> {
    use crate::services::discord::inflight::{inflight_state_path, lock_inflight_state_path};
    let inflight_path = inflight_state_path(inflight_root, provider, channel_id);
    let _inflight_guard =
        lock_inflight_state_path(&inflight_path).map_err(|_| PendingBindCheckError::Read)?;
    let owned = fs::read_to_string(&inflight_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<InflightTurnState>(&raw).ok())
        .is_some_and(|inflight| {
            identity.matches_state(&inflight) && inflight.status_message_id == Some(panel_msg_id)
        });
    if !owned {
        return Ok(PendingBindOwnedRemovalOutcome::OwnershipMismatch);
    }
    let _store_guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = load_channel_checked_in_root(root, provider, token_hash, channel_id)?;
    let before = entries.len();
    entries.retain(|entry| !(entry.id == panel_msg_id && entry.is_pending_bind()));
    if entries.iter().any(|entry| entry.id == panel_msg_id) {
        return Err(PendingBindCheckError::DeleteQueued);
    }
    if entries.len() == before {
        return Ok(PendingBindOwnedRemovalOutcome::OwnedRecordMissing);
    }
    save_channel_checked_in_root(root, provider, token_hash, channel_id, &entries)?;
    Ok(PendingBindOwnedRemovalOutcome::OwnedRecordRemoved)
}

/// Record a just-sent panel id as a pending bind: it is live-protected until the
/// inflight bind either lands, the same turn is still in the bind window, or the
/// record ages past the unclaimed grace and becomes an ordinary stranded delete.
pub(in crate::services::discord) fn enqueue_pending_bind(
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
    turn_identity: Option<InflightTurnIdentity>,
) {
    let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
        return;
    };
    enqueue_pending_bind_in_root(
        &root,
        provider,
        token_hash,
        channel_id,
        panel_msg_id,
        turn_identity,
    );
}

/// Checked counterpart of [`remove_pending_bind_if_owned_in_root`] for releasing a binding.
pub(in crate::services::discord) fn remove_pending_bind_if_owned_checked(
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
    identity: &InflightTurnIdentity,
) -> Result<PendingBindOwnedRemovalOutcome, PendingBindCheckError> {
    let (Some(root), Some(inflight_root)) = (
        runtime_store::discord_status_panel_orphans_root(),
        runtime_store::discord_inflight_root(),
    ) else {
        return Err(PendingBindCheckError::Read);
    };
    remove_pending_bind_if_owned_checked_in_root(
        &root,
        &inflight_root,
        provider,
        token_hash,
        channel_id,
        panel_msg_id,
        identity,
    )
}

fn test_inflight(
    provider: &ProviderKind,
    channel_id: u64,
    user_msg_id: u64,
    status_message_id: Option<u64>,
    current_msg_id: u64,
    turn_start_offset: Option<u64>,
) -> InflightTurnState {
    let mut state: InflightTurnState = serde_json::from_value(serde_json::json!({
        "version": 9,
        "provider": provider.as_str(),
        "channel_id": channel_id,
        "channel_name": "orphan-store-test",
        "request_owner_user_id": user_msg_id,
        "user_msg_id": user_msg_id,
        "current_msg_id": current_msg_id,
        "current_msg_len": 0,
        "user_text": "test",
        "source": "text",
        "session_id": null,
        "tmux_session_name": "AgentDesk-test",
        "output_path": null,
        "input_fifo_path": null,
        "last_offset": 0,
        "full_response": "",
        "response_sent_offset": 0,
        "started_at": "2026-01-01 00:00:00",
        "updated_at": "2026-01-01 00:00:00"
    }))
    .expect("test inflight state");
    state.status_message_id = status_message_id;
    state.turn_start_offset = turn_start_offset;
    state
}

#[test]
fn enqueue_is_idempotent_and_removable() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    let provider = ProviderKind::Codex;
    let token = "tok";
    enqueue_in_root(root, &provider, token, 100, 5001);
    enqueue_in_root(root, &provider, token, 100, 5001);
    enqueue_in_root(root, &provider, token, 100, 5002);
    let mut pending = load_pending_in_root(root, &provider, token);
    pending.sort();
    assert_eq!(pending, vec![(100, 5001), (100, 5002)]);

    remove_in_root(root, &provider, token, 100, 5001);
    assert_eq!(
        load_pending_in_root(root, &provider, token),
        vec![(100, 5002)]
    );

    remove_in_root(root, &provider, token, 100, 5002);
    assert!(load_pending_in_root(root, &provider, token).is_empty());
}

#[test]
fn legacy_id_files_load_as_stranded_entries() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    let provider = ProviderKind::Claude;
    let token = "tok";
    let path = channel_file_path_in_root(root, &provider, token, 100);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(&path, "[5001,5002]").expect("legacy ids");

    let entries = load_channel_in_root(root, &provider, token, 100);

    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .all(|entry| entry.kind == StatusPanelOrphanKind::Stranded)
    );
    assert_eq!(
        entries.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        vec![5001, 5002]
    );
}

#[test]
fn orphan_drain_placeholder_is_live_defers_only_exact_live_anchor() {
    assert!(orphan_drain_placeholder_is_live(Some(5555), 5555));
    assert!(!orphan_drain_placeholder_is_live(Some(0), 0));
    assert!(!orphan_drain_placeholder_is_live(Some(9999), 5555));
    assert!(!orphan_drain_placeholder_is_live(None, 5555));
}

#[test]
fn pending_bind_drain_removes_record_when_bind_landed_without_delete() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    let provider = ProviderKind::Claude;
    let token = "tok";
    let channel_id = 100;
    let panel_id = 5001;
    let live = test_inflight(&provider, channel_id, 7001, Some(panel_id), 6001, Some(10));
    enqueue_pending_bind_in_root(
        root,
        &provider,
        token,
        channel_id,
        panel_id,
        Some(InflightTurnIdentity::from_state(&live)),
    );

    let outcome = prepare_pending_bind_for_drain_in_root(
        root,
        &provider,
        token,
        channel_id,
        panel_id,
        Some(&live),
    );

    assert_eq!(outcome, PendingBindDrainOutcome::RemovedBoundPanel);
    assert!(
        load_pending_in_root(root, &provider, token).is_empty(),
        "case (a): once inflight owns the pending id, drain removes the record and never deletes the live panel"
    );
}

#[test]
fn pending_bind_exact_owner_remove_keeps_record_after_reownership() {
    let root = tempfile::tempdir().expect("tempdir");
    let orphan_root = root.path().join("orphans");
    let inflight_root = root.path().join("inflight");
    let provider = ProviderKind::Claude;
    let token = "tok";
    let channel_id = 100;
    let panel_id = 5001;
    let original = test_inflight(&provider, channel_id, 7001, Some(panel_id), 6001, Some(10));
    let replacement = test_inflight(&provider, channel_id, 7002, Some(5002), 6002, Some(20));
    enqueue_pending_bind_in_root(
        &orphan_root,
        &provider,
        token,
        channel_id,
        panel_id,
        Some(InflightTurnIdentity::from_state(&original)),
    );
    let inflight_path = crate::services::discord::inflight::inflight_state_path(
        &inflight_root,
        &provider,
        channel_id,
    );
    fs::create_dir_all(inflight_path.parent().expect("inflight parent")).expect("mkdir inflight");
    fs::write(
        &inflight_path,
        serde_json::to_string_pretty(&replacement).expect("replacement json"),
    )
    .expect("persist replacement");

    assert_eq!(
        remove_pending_bind_if_owned_in_root(
            &orphan_root,
            &inflight_root,
            &provider,
            token,
            channel_id,
            panel_id,
            &InflightTurnIdentity::from_state(&original),
        ),
        PendingBindOwnedRemovalOutcome::OwnershipMismatch
    );
    assert_eq!(
        load_pending_in_root(&orphan_root, &provider, token),
        vec![(channel_id, panel_id)]
    );
}

#[test]
fn pending_bind_exact_owner_remove_clears_matching_record() {
    let root = tempfile::tempdir().expect("tempdir");
    let orphan_root = root.path().join("orphans");
    let inflight_root = root.path().join("inflight");
    let provider = ProviderKind::Claude;
    let token = "tok";
    let channel_id = 100;
    let panel_id = 5001;
    let live = test_inflight(&provider, channel_id, 7001, Some(panel_id), 6001, Some(10));
    enqueue_pending_bind_in_root(
        &orphan_root,
        &provider,
        token,
        channel_id,
        panel_id,
        Some(InflightTurnIdentity::from_state(&live)),
    );
    let inflight_path = crate::services::discord::inflight::inflight_state_path(
        &inflight_root,
        &provider,
        channel_id,
    );
    fs::create_dir_all(inflight_path.parent().expect("inflight parent")).expect("mkdir inflight");
    fs::write(
        &inflight_path,
        serde_json::to_string_pretty(&live).expect("live json"),
    )
    .expect("persist live owner");

    assert_eq!(
        remove_pending_bind_if_owned_in_root(
            &orphan_root,
            &inflight_root,
            &provider,
            token,
            channel_id,
            panel_id,
            &InflightTurnIdentity::from_state(&live),
        ),
        PendingBindOwnedRemovalOutcome::OwnedRecordRemoved
    );
    assert!(load_pending_in_root(&orphan_root, &provider, token).is_empty());
}

#[test]
fn pending_bind_exact_owner_remove_restores_missing_protection_after_reownership() {
    let root = tempfile::tempdir().expect("tempdir");
    let orphan_root = root.path().join("orphans");
    let inflight_root = root.path().join("inflight");
    let provider = ProviderKind::Claude;
    let token = "tok";
    let channel_id = 100;
    let panel_id = 5001;
    let original = test_inflight(&provider, channel_id, 7001, Some(panel_id), 6001, Some(10));
    let replacement = test_inflight(&provider, channel_id, 7002, Some(5002), 6002, Some(20));
    let inflight_path = crate::services::discord::inflight::inflight_state_path(
        &inflight_root,
        &provider,
        channel_id,
    );
    fs::create_dir_all(inflight_path.parent().expect("inflight parent")).expect("mkdir inflight");
    fs::write(
        &inflight_path,
        serde_json::to_string_pretty(&replacement).expect("replacement json"),
    )
    .expect("persist replacement");

    assert_eq!(
        remove_pending_bind_if_owned_in_root(
            &orphan_root,
            &inflight_root,
            &provider,
            token,
            channel_id,
            panel_id,
            &InflightTurnIdentity::from_state(&original),
        ),
        PendingBindOwnedRemovalOutcome::OwnershipMismatch
    );
    assert_eq!(
        load_pending_in_root(&orphan_root, &provider, token),
        vec![(channel_id, panel_id)]
    );
}

#[test]
fn pending_bind_drain_defers_same_turn_unbound_window() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    let provider = ProviderKind::Claude;
    let token = "tok";
    let channel_id = 100;
    let panel_id = 5001;
    let live = test_inflight(&provider, channel_id, 7001, Some(4999), 6001, Some(10));
    enqueue_pending_bind_in_root(
        root,
        &provider,
        token,
        channel_id,
        panel_id,
        Some(InflightTurnIdentity::from_state(&live)),
    );

    let outcome = prepare_pending_bind_for_drain_in_root(
        root,
        &provider,
        token,
        channel_id,
        panel_id,
        Some(&live),
    );
    let entries = load_channel_in_root(root, &provider, token, channel_id);

    assert_eq!(outcome, PendingBindDrainOutcome::Deferred);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, StatusPanelOrphanKind::PendingBind);
    assert_eq!(
        entries[0].pending_bind_drain_cycles, 0,
        "case (b): same-turn live row is still inside the bind window, not aging toward delete"
    );
}

#[test]
fn pending_bind_unclaimed_after_grace_reclassifies_to_stranded_delete_path() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    let provider = ProviderKind::Claude;
    let token = "tok";
    let channel_id = 100;
    let panel_id = 5001;
    let original = test_inflight(&provider, channel_id, 7001, None, 6001, Some(10));
    enqueue_pending_bind_in_root(
        root,
        &provider,
        token,
        channel_id,
        panel_id,
        Some(InflightTurnIdentity::from_state(&original)),
    );

    assert_eq!(
        prepare_pending_bind_for_drain_in_root(root, &provider, token, channel_id, panel_id, None),
        PendingBindDrainOutcome::Deferred
    );
    assert_eq!(
        prepare_pending_bind_for_drain_in_root(root, &provider, token, channel_id, panel_id, None),
        PendingBindDrainOutcome::Deferred
    );
    assert_eq!(
        prepare_pending_bind_for_drain_in_root(root, &provider, token, channel_id, panel_id, None),
        PendingBindDrainOutcome::ReclassifiedToStranded
    );
    let entries = load_channel_in_root(root, &provider, token, channel_id);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, StatusPanelOrphanKind::Stranded);
    assert!(
        stranded_orphan_drain_should_delete(None, panel_id),
        "case (c): after two grace cycles an unclaimed pending bind follows the normal stranded delete path"
    );
}

#[test]
fn enqueue_skips_zero_ids_and_scopes_by_token() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    let provider = ProviderKind::Claude;
    enqueue_in_root(root, &provider, "tok2", 0, 5001);
    enqueue_in_root(root, &provider, "tok2", 100, 0);
    assert!(load_pending_in_root(root, &provider, "tok2").is_empty());

    enqueue_in_root(root, &provider, "bot_a", 100, 5001);
    enqueue_in_root(root, &provider, "bot_b", 100, 6001);
    assert_eq!(
        load_pending_in_root(root, &provider, "bot_a"),
        vec![(100, 5001)]
    );
    assert_eq!(
        load_pending_in_root(root, &provider, "bot_b"),
        vec![(100, 6001)]
    );
}

#[test]
fn footer_mode_status_panel_orphan_enqueue_is_noop_at_store_api() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    let provider = ProviderKind::Claude;

    enqueue_separate_status_panel_orphan_in_root_for_flags(root, true, &provider, "tok", 100, 5001);

    assert!(
        load_pending_in_root(root, &provider, "tok").is_empty(),
        "flag-on footer-mode turns must not create panel orphan records"
    );
}

#[test]
fn flag_off_status_panel_orphan_enqueue_preserves_original_store_behavior() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    let provider = ProviderKind::Claude;

    enqueue_separate_status_panel_orphan_in_root_for_flags(
        root, false, &provider, "tok", 100, 5001,
    );

    assert!(load_pending_in_root(root, &provider, "tok").is_empty());

    enqueue_in_root(root, &provider, "tok", 100, 5001);
    enqueue_separate_status_panel_orphan_in_root_for_flags(
        root, false, &provider, "tok", 100, 5002,
    );
    assert_eq!(
        load_pending_in_root(root, &provider, "tok"),
        vec![(100, 5001)]
    );
}

#[test]
fn drain_committed_delete_emits_relay_delete() {
    let _guard = crate::services::observability::test_runtime_lock();
    crate::services::observability::reset_for_tests();

    let ok: Result<(), serenity::Error> = Ok(());
    emit_orphan_drain_delete(
        &ProviderKind::Codex,
        4242,
        9001,
        &ok,
        terminal_delete_outcome(&ok, false).unwrap(),
    );

    let events = crate::services::observability::events::recent(50);
    let event = events
        .iter()
        .find(|event| event.event_type == "relay_delete")
        .expect("relay_delete should be in the recent ring");
    assert_eq!(event.channel_id, Some(4242));
    assert_eq!(event.payload["message_id"], 9001);
    assert_eq!(event.payload["source"], "status_panel_orphan_store_drain");
    assert_eq!(event.payload["operation_kind"], "delete_nonterminal");
    assert_eq!(event.payload["outcome"], "committed");
    assert_eq!(event.payload["status"], "committed");
}

/// Fixture for one owned pending bind: (orphan root, inflight root, live owner identity).
fn owned_pending_bind_fixture(
    root: &Path,
    provider: &ProviderKind,
    channel_id: u64,
    panel_id: u64,
) -> (PathBuf, PathBuf, InflightTurnIdentity) {
    let orphan_root = root.join("orphans");
    let inflight_root = root.join("inflight");
    let live = test_inflight(provider, channel_id, 7001, Some(panel_id), 6001, Some(10));
    let inflight_path = crate::services::discord::inflight::inflight_state_path(
        &inflight_root,
        provider,
        channel_id,
    );
    fs::create_dir_all(inflight_path.parent().expect("inflight parent")).expect("mkdir inflight");
    fs::write(&inflight_path, serde_json::to_string_pretty(&live).unwrap()).expect("owner row");
    let identity = InflightTurnIdentity::from_state(&live);
    enqueue_pending_bind_in_root(
        &orphan_root,
        provider,
        "tok",
        channel_id,
        panel_id,
        Some(identity.clone()),
    );
    (orphan_root, inflight_root, identity)
}

/// Makes `dir` read-only and returns its permissions to restore; a fault that does not
/// take effect (running as root) fails the test instead of passing it vacuously.
#[cfg(unix)]
fn make_read_only(dir: &Path) -> fs::Permissions {
    let original = fs::metadata(dir).expect("store dir").permissions();
    let mut read_only = original.clone();
    read_only.set_readonly(true);
    fs::set_permissions(dir, read_only).expect("read-only store dir");
    assert!(
        fs::File::create(dir.join(".fault-probe")).is_err(),
        "the read-only fault did not take effect (running as root?)"
    );
    original
}

#[test]
fn checked_pending_bind_removal_reports_only_proven_store_states() {
    let provider = ProviderKind::Claude;
    let (channel_id, panel_id) = (5_708_201, 5_708_202);
    type Fault = fn(&Path, &Path) -> Option<Box<dyn FnOnce()>>;
    let invalid_utf8: Fault = |file, _| {
        let mut bytes = fs::read(file).expect("pending bind file");
        bytes.push(0xFF);
        fs::write(file, bytes).expect("unreadable store file");
        None
    };
    let corrupt: Fault = |file, _| {
        fs::write(file, "[{\"id\": 5708202, \"kind\": \"pending_").expect("corrupt file");
        None
    };
    #[cfg(unix)]
    let deny_write: Fault = |_, dir| {
        let original = make_read_only(dir);
        let dir = dir.to_path_buf();
        Some(Box::new(move || {
            fs::set_permissions(dir, original).expect("restore store dir");
        }))
    };
    #[cfg(windows)]
    let deny_write: Fault = |file, _| {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ permits the store read but denies replacement and deletion.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(file)
            .expect("hold store file without write/delete sharing");
        Some(Box::new(move || drop(held)))
    };
    let cases: [(&str, Fault, bool, PendingBindCheckError); 4] = [
        ("read", invalid_utf8, false, PendingBindCheckError::Read),
        ("parse", corrupt, false, PendingBindCheckError::Parse),
        (
            "last-record delete",
            deny_write,
            false,
            PendingBindCheckError::Write,
        ),
        (
            "atomic write",
            deny_write,
            true,
            PendingBindCheckError::Write,
        ),
    ];
    for (label, fault, other_record, expected) in cases {
        let temp = tempfile::tempdir().expect("tempdir");
        let (orphan_root, inflight_root, identity) =
            owned_pending_bind_fixture(temp.path(), &provider, channel_id, panel_id);
        if other_record {
            enqueue_in_root(&orphan_root, &provider, "tok", channel_id, panel_id + 1);
        }
        let file = channel_file_path_in_root(&orphan_root, &provider, "tok", channel_id);
        let dir = file.parent().expect("store dir").to_path_buf();
        let restore = fault(&file, &dir);
        let outcome = remove_pending_bind_if_owned_checked_in_root(
            &orphan_root,
            &inflight_root,
            &provider,
            "tok",
            channel_id,
            panel_id,
            &identity,
        );
        if let Some(restore) = restore {
            restore();
        }
        let still_on_disk = String::from_utf8_lossy(&fs::read(&file).unwrap_or_default())
            .contains(&panel_id.to_string());
        assert!(
            still_on_disk,
            "{label}: the fault left the pending bind on disk"
        );
        assert!(
            !matches!(
                outcome,
                Ok(PendingBindOwnedRemovalOutcome::OwnedRecordRemoved
                    | PendingBindOwnedRemovalOutcome::OwnedRecordMissing)
            ),
            "{label}: reported {outcome:?} while the pending bind is still on disk"
        );
        assert_eq!(outcome, Err(expected), "{label}");
    }
}

#[test]
fn checked_pending_bind_removal_proves_removal_and_never_queues_a_delete() {
    let provider = ProviderKind::Claude;
    let (channel_id, panel_id) = (5_708_211, 5_708_212);
    let temp = tempfile::tempdir().expect("tempdir");
    let (orphan_root, inflight_root, identity) =
        owned_pending_bind_fixture(temp.path(), &provider, channel_id, panel_id);
    let remove = |identity: &InflightTurnIdentity| {
        remove_pending_bind_if_owned_checked_in_root(
            &orphan_root,
            &inflight_root,
            &provider,
            "tok",
            channel_id,
            panel_id,
            identity,
        )
    };
    assert_eq!(
        remove(&identity),
        Ok(PendingBindOwnedRemovalOutcome::OwnedRecordRemoved)
    );
    assert!(load_pending_in_root(&orphan_root, &provider, "tok").is_empty());
    assert_eq!(
        remove(&identity),
        Ok(PendingBindOwnedRemovalOutcome::OwnedRecordMissing)
    );

    // A queued stranded delete for the same panel blocks the release, in either file format.
    enqueue_in_root(&orphan_root, &provider, "tok", channel_id, panel_id);
    assert_eq!(remove(&identity), Err(PendingBindCheckError::DeleteQueued));
    let file = channel_file_path_in_root(&orphan_root, &provider, "tok", channel_id);
    fs::write(&file, format!("[{panel_id}]")).expect("legacy id array");
    assert_eq!(remove(&identity), Err(PendingBindCheckError::DeleteQueued));
    fs::write(&file, format!("[{}]", panel_id + 7)).expect("legacy id array");
    assert_eq!(
        remove(&identity),
        Ok(PendingBindOwnedRemovalOutcome::OwnedRecordMissing)
    );
    fs::remove_file(&file).expect("reset store");

    // Unlike the legacy helper, a mismatch never writes delete protection.
    let mut stranger = identity.clone();
    stranger.user_msg_id += 1;
    assert_eq!(
        remove(&stranger),
        Ok(PendingBindOwnedRemovalOutcome::OwnershipMismatch)
    );
    assert!(load_pending_in_root(&orphan_root, &provider, "tok").is_empty());
}

// On an O channel the drain keeps a record whose inflight row is unreadable or names it after the
// first read, and deletes it once the row is gone.
#[tokio::test]
async fn o_channel_drain_keeps_unreadable_or_late_owned_records_until_proven_absent() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::test_fixtures::discord_http::MockDiscord;
    const CH: u64 = 848_401;
    const PANEL: u64 = 848_402;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[(CH, ClaudeTui)]);
    let (provider, shared) = (
        ProviderKind::Claude,
        crate::services::discord::make_shared_data_for_tests(),
    );
    let discord = MockDiscord::start().await;
    let root = runtime_store::discord_inflight_root().unwrap();
    let row_path = crate::services::discord::inflight::inflight_state_path(&root, &provider, CH);
    std::fs::create_dir_all(row_path.parent().unwrap()).unwrap();
    let row = serde_json::to_vec(&test_inflight(&provider, CH, 1, None, PANEL, None)).unwrap();
    enqueue(&provider, "tok", CH, PANEL);
    std::fs::write(&row_path, "{").unwrap();
    assert_eq!(
        drain(&discord.http, &shared, &provider, "tok").await,
        0,
        "unreadable row"
    );
    std::fs::remove_file(&row_path).unwrap();
    let late = |_| std::fs::write(&row_path, &row).unwrap();
    assert_eq!(
        drain_with(&discord.http, &shared, &provider, "tok", late).await,
        0,
        "late owner"
    );
    let deletes = || {
        discord
            .calls_for(CH)
            .into_iter()
            .filter(|c| c.starts_with("DELETE"))
            .count()
    };
    assert_eq!(
        (deletes(), is_queued(&provider, "tok", CH, PANEL)),
        (0, true)
    );
    std::fs::remove_file(&row_path).unwrap();
    assert_eq!(drain(&discord.http, &shared, &provider, "tok").await, 1);
    assert_eq!(
        (deletes(), is_queued(&provider, "tok", CH, PANEL)),
        (1, false)
    );
}

#[tokio::test]
async fn archived_thread_delete_drains_once_without_consuming_other_rejections() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};

    const CHANNEL: u64 = 977_401;
    const PANEL: u64 = 977_402;
    for (status, code, native, cleared) in [
        (400, 50083, false, true),
        (400, 50035, false, false),
        (401, 50083, false, false),
        (400, 50083, true, true),
        (403, 50013, true, false),
    ] {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _boot =
            crate::services::tui_o::cutover::test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let token = &shared.token_hash;
        let root = runtime_store::discord_status_panel_orphans_root().unwrap();
        let mut entry = StatusPanelOrphanEntry::stranded(PANEL);
        if native {
            entry.kind = StatusPanelOrphanKind::NativePlaceholder;
        }
        upsert_entry_in_root(&root, &provider, token, CHANNEL, entry).unwrap();
        let discord = MockDiscord::start_with(Arc::new(move |method, path| {
            if method.as_str() == "DELETE" {
                return Some((
                    status,
                    serde_json::json!({"code": code, "message": "Thread is archived"}),
                ));
            }
            let message = message_json(
                PANEL,
                CHANNEL,
                42,
                INTAKE_ANCHOR,
                "2026-10-02T00:00:00+00:00",
            );
            Some((
                200,
                if path.ends_with("/users/@me") {
                    message["author"].clone()
                } else {
                    message
                },
            ))
        }))
        .await;
        let deletes = || {
            discord
                .calls_for(CHANNEL)
                .iter()
                .filter(|call| {
                    call.starts_with("DELETE") && call.ends_with(&format!("/messages/{PANEL}"))
                })
                .count()
        };
        let (count, events) = crate::services::observability::events::test_capture::capture_async(
            drain(&discord.http, &shared, &provider, token),
        )
        .await;
        assert_eq!(count, usize::from(cleared));
        let event = events
            .iter()
            .find(|event| {
                event.event_type == "relay_delete" && event.payload["message_id"] == PANEL
            })
            .unwrap();
        assert_eq!(
            event.payload["outcome"],
            if cleared { "thread_archived" } else { "failed" }
        );
        assert_eq!(deletes(), 1);
        assert_eq!(is_queued(&provider, token, CHANNEL, PANEL), !cleared);
        assert_eq!(drain(&discord.http, &shared, &provider, token).await, 0);
        assert_eq!(deletes(), if cleared { 1 } else { 2 });
    }
}

#[test]
fn subagent_card_recovery_does_not_use_new_run_notice_to_reopen_old_card() {
    use chrono::{Duration, Utc};
    use std::io::Write;
    let mut parent = tempfile::NamedTempFile::new().unwrap();
    let launched = Utc::now() - Duration::seconds(5);
    let source = SubagentSource {
        parent: parent.path().to_path_buf(),
        agent: "child".into(),
        tool: "old-tool".into(),
        offset: 0,
        resumed: false,
        launched,
    };
    let at = launched + Duration::seconds(1);
    writeln!(
        parent,
        "{}",
        json!({"timestamp":at,"type":"user",
        "message":{"content":[{"type":"tool_result","tool_use_id":"new-tool"}]},
        "toolUseResult":{"success":true,"resumedAgentId":"child"}})
    )
    .unwrap();
    writeln!(parent, "{}", json!({"timestamp":at + Duration::seconds(1),"type":"user",
        "uuid":"new-run-failure","origin":{"kind":"task-notification"},
        "message":{"content":"<task-notification><task-id>child</task-id><status>failed</status><summary>Agent failed</summary></task-notification>"}})).unwrap();
    assert_eq!(source.clone().outcome("알 수 없음"), Some("알 수 없음"));
    assert_eq!(source.outcome("완료"), Some("완료"));
}

#[test]
fn stale_provisional_child_completion_does_not_outvote_a_parent_wait() {
    use chrono::{Duration, Utc};
    use std::io::Write;
    let mut parent = tempfile::NamedTempFile::new().unwrap();
    let launched = Utc::now() - Duration::hours(25);
    let source = SubagentSource {
        parent: parent.path().to_owned(),
        agent: "child".into(),
        tool: "launch".into(),
        offset: 0,
        resumed: false,
        launched,
    };
    assert_eq!(source.clone().outcome("완료"), Some("완료"));
    writeln!(parent, "{}", json!({"timestamp":launched + Duration::seconds(1),"type":"user",
        "uuid":"waiting","origin":{"kind":"task-notification"},
        "message":{"content":"<task-notification><task-id>child</task-id><tool-use-id>launch</tool-use-id><status>completed</status><summary>Agent is waiting on its own background work</summary></task-notification>"}})).unwrap();
    assert_eq!(source.outcome("완료"), Some("알 수 없음"));
}
