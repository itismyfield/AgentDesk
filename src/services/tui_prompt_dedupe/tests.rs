use super::*;

// Probes that break whenever another test in the process touches STATE (resets or try_lock contention).
const PRIVATE_REGISTRY_TESTS: &[&str] = &[
    "services::tui_prompt_dedupe::shadow_peek::tests::existing_binding_peek_semantics_are_preserved",
    "services::tui_prompt_dedupe::shadow_peek::tests::detailed_binding_peek_distinguishes_busy_without_mutating_state",
    "services::tui_prompt_dedupe::shadow_peek::tests::detailed_binding_peek_recovers_poison_with_existing_optional_semantics",
    "services::tui_prompt_dedupe::tests::reconcile_holds_source_authority_across_read_decision_and_replacement",
];
const PRIVATE_REGISTRY_CHILD: &str = "ADK_DEDUPE_PRIVATE_REGISTRY_TEST";
// When set, each probe body appends its test name so the list can be checked end to end.
const PRIVATE_REGISTRY_TRACE: &str = "ADK_DEDUPE_PRIVATE_REGISTRY_TRACE";

fn listed_private_registry_test(test_name: &str) -> &str {
    let test_name = test_name
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .expect("crate-qualified test name");
    assert!(
        PRIVATE_REGISTRY_TESTS.contains(&test_name),
        "{test_name} must be listed in PRIVATE_REGISTRY_TESTS"
    );
    test_name
}

// A private process gives lock-state probes their own registry, including unguarded readers.
// Returns true in the shared process, which must then return without running the body.
pub(super) fn run_with_private_registry(test_name: &str) -> bool {
    let test_name = listed_private_registry_test(test_name);
    if std::env::var(PRIVATE_REGISTRY_CHILD).as_deref() == Ok(test_name) {
        return false;
    }
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test_name, "--format=pretty", "--color=never"])
        .env(PRIVATE_REGISTRY_CHILD, test_name)
        .output()
        .expect("start private registry test process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stdout
                .lines()
                .any(|line| line == format!("test {test_name} ... ok"))
            && stdout.contains("test result: ok. 1 passed; 0 failed; 0 ignored;"),
        "private registry test {test_name} failed ({status}):\n{stdout}\n{stderr}",
        status = output.status,
    );
    true
}

// First line of a probe body: the body may only run inside its own private registry process.
pub(super) fn assert_private_registry_body(test_name: &str) {
    let test_name = listed_private_registry_test(test_name);
    assert_eq!(
        std::env::var(PRIVATE_REGISTRY_CHILD).as_deref(),
        Ok(test_name),
        "{test_name} body ran outside its private registry process"
    );
    if let Some(trace) = std::env::var_os(PRIVATE_REGISTRY_TRACE) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(trace)
            .expect("open private registry trace");
        writeln!(file, "{test_name}").expect("write private registry trace");
    }
}

fn reset_state() {
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    *state = TuiPromptDedupeState::default();
    Instant::reset();
}

#[cfg(test)]
#[cfg(unix)]
mod continuation_tests {
    use super::*;

    /// Claude reports the continuation's transcript, here next to the one the pane is bound to.
    fn adopt(command: &str, payload: &str) -> Option<(String, String)> {
        let tmux = resolve_tmux_session_name("claude", command).unwrap();
        let bound = runtime_binding_for_tmux_session(&tmux).unwrap().output_path;
        let path = std::path::Path::new(&bound).with_file_name(format!("{payload}.jsonl"));
        let payload_json = serde_json::json!({ "transcript_path": path });
        let hook = binding_events::HookSignal::from_payload("stop", &payload_json);
        adopt_claude_continuation_session(command, payload, &hook)
            .expect("no binding event failure")
    }

    /// A Claude transcript's first line, which names its session.
    fn first_row(session: &str) -> String {
        format!(
            "{}\n",
            serde_json::json!({"type": "mode", "sessionId": session})
        )
    }

    #[test]
    fn claude_hook_payload_adopts_sibling_continuation_once_without_cursor_reset() {
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        reset_state();
        let tmp = tempfile::tempdir().unwrap();
        let old_session = uuid::Uuid::new_v4().to_string();
        let new_session = uuid::Uuid::new_v4().to_string();
        let old_path = tmp.path().join(format!("{old_session}.jsonl"));
        let new_path = tmp.path().join(format!("{new_session}.jsonl"));
        std::fs::write(&old_path, first_row(&old_session)).unwrap();
        std::fs::write(&new_path, first_row(&new_session)).unwrap();
        let tmux = format!("tmux-4423-continuation-{}", std::process::id());
        register_provider_session("claude", &old_session, &tmux);
        register_tmux_runtime_binding(
            &tmux,
            TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: old_path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(old_session.clone()),
                last_offset: 99,
                relay_last_offset: Some(99),
            },
        );

        let adopted =
            adopt(&old_session, &new_session).expect("safe sibling continuation adoption");
        assert_eq!(adopted.0, tmux);
        assert_eq!(adopted.1, new_path.display().to_string());
        let binding = runtime_binding_for_tmux_session(&tmux).unwrap();
        assert_eq!(binding.session_id.as_deref(), Some(new_session.as_str()));
        assert_eq!(binding.output_path, new_path.display().to_string());
        assert_eq!(binding.last_offset, 0);
        assert_eq!(
            provider_session_for_tmux("claude", &tmux).as_deref(),
            Some(old_session.as_str()),
            "future waits must keep using the live process's cached hook command UUID"
        );

        assert!(adopt(&old_session, &new_session).is_some());
        let mut progressed = runtime_binding_for_tmux_session(&tmux).unwrap();
        progressed.last_offset = 4;
        register_tmux_runtime_binding(&tmux, progressed);
        assert!(adopt(&old_session, &new_session).is_some());
        assert_eq!(
            runtime_binding_for_tmux_session(&tmux).unwrap().last_offset,
            4,
            "subsequent old-query/new-payload hooks must not rewind the adopted cursor"
        );
    }

    /// #5212. Every hook after the first one takes the "already adopted" early
    /// return, so that branch is the only thing keeping the adopted-session
    /// authority young. Without its write the authority is a write-once fact
    /// stamped at the first adoption: a pane outliving `ROTATION_RECORD_TTL` loses
    /// it to the prune while Claude still runs the adopted session, and rehydration
    /// reverts delivery to the launch script's stale UUID (#5188). The prune has
    /// one observable effect — the pane's authority is gone — so the test puts the
    /// store in that state through the production retirement path and re-reports.
    /// A branch that restates the authority writes the record back; one that only
    /// reads leaves it missing for the rest of the pane's life.
    #[test]
    fn hook_re_report_restates_the_adopted_session_authority() {
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let _rotations = lock_claude_session_rotations_for_tests();
        reset_state();
        let tmp = tempfile::tempdir().unwrap();
        let command_session = uuid::Uuid::new_v4().to_string();
        let payload_session = uuid::Uuid::new_v4().to_string();
        let adopted_path = tmp.path().join(format!("{payload_session}.jsonl"));
        std::fs::write(&adopted_path, first_row(&payload_session)).unwrap();
        let tmux = format!("tmux-5212-readopt-{}", std::process::id());
        // The pane already adopted `payload_session`; the live Claude process still
        // addresses hooks with its cached launch-time UUID.
        register_provider_session("claude", &command_session, &tmux);
        register_tmux_runtime_binding(
            &tmux,
            TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: adopted_path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(payload_session.clone()),
                last_offset: 12,
                relay_last_offset: Some(12),
            },
        );

        let adopted = adopt(&command_session, &payload_session)
            .expect("a re-report of the adopted session still resolves the pane");
        assert_eq!(adopted, (tmux.clone(), adopted_path.display().to_string()));
        assert!(
            claude_session_rotation_for_tmux(&tmux).is_none(),
            "this branch records no rotation, so its own authority write is the \
         only one on this path"
        );
        assert_eq!(
            hook_adopted_claude_session_id(&tmux).as_deref(),
            Some(payload_session.as_str()),
            "a hook that re-reports an already-adopted session must still state the \
         adopted-session authority"
        );

        // What ROTATION_RECORD_TTL leaves behind 12h after a write-once stamp.
        assert!(forget_hook_adopted_claude_session_id(&tmux));
        assert!(hook_adopted_claude_session_id(&tmux).is_none());

        // The pane is alive and keeps reporting, which is what makes 12h
        // unreachable in production.
        adopt(&command_session, &payload_session)
            .expect("a still-bound pane keeps adopting on every later hook");
        assert_eq!(
            hook_adopted_claude_session_id(&tmux).as_deref(),
            Some(payload_session.as_str()),
            "the re-report must RESTATE the authority with a fresh record, not read \
         it: an authority written once at adoption is pruned at \
         ROTATION_RECORD_TTL and rehydration reverts the pane to the launch \
         script's frozen transcript (#5188)"
        );
        assert_eq!(
            runtime_binding_for_tmux_session(&tmux).unwrap().last_offset,
            12,
            "and the refresh must not rewind the adopted continuation cursor"
        );
    }
}

// U-10 `advance_tmux_runtime_binding_offset` is the cold-start entry
// point used by relay readers to record where they left off. Calls with
// a mismatched output_path that is not the configured relay override
// must be rejected — otherwise a sibling reader writing the wrong path
// could fast-forward our offset past unread frames.
#[test]
fn advance_offset_rejects_mismatched_path_when_relay_override_differs() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    register_tmux_runtime_binding(
        "tmux-cold",
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: "/tmp/primary.jsonl".to_string(),
            relay_output_path: Some("/tmp/relay.jsonl".to_string()),
            input_fifo_path: None,
            session_id: None,
            last_offset: 0,
            relay_last_offset: None,
        },
    );

    // Primary path advances `last_offset` and (because relay override
    // is set) leaves `relay_last_offset` alone.
    assert!(advance_tmux_runtime_binding_offset(
        "tmux-cold",
        "/tmp/primary.jsonl",
        500
    ));
    let after_primary = runtime_binding_for_tmux_session("tmux-cold").unwrap();
    assert_eq!(after_primary.last_offset, 500);
    assert!(after_primary.relay_last_offset.is_none());

    // Relay override path advances `relay_last_offset`.
    assert!(advance_tmux_runtime_binding_offset(
        "tmux-cold",
        "/tmp/relay.jsonl",
        900
    ));
    let after_relay = runtime_binding_for_tmux_session("tmux-cold").unwrap();
    assert_eq!(after_relay.relay_last_offset, Some(900));

    // An unrelated path is rejected and does not corrupt either offset.
    assert!(!advance_tmux_runtime_binding_offset(
        "tmux-cold",
        "/tmp/wrong.jsonl",
        9999
    ));
    let after_wrong = runtime_binding_for_tmux_session("tmux-cold").unwrap();
    assert_eq!(after_wrong.last_offset, 500);
    assert_eq!(after_wrong.relay_last_offset, Some(900));
}

#[test]
fn suppresses_exact_pending_prompt() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    record_discord_originated_prompt("claude", "tmux-a", "hello");

    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-a", "hello"),
        PromptObservation::SuppressedDiscordDuplicate
    );
}

// #3105 (codex P1 sub-case B): evicting a dead/orphaned mirror must drop BOTH
// the runtime binding (which the idle relay loop iterates) AND the channel
// mirror (which the drift-alert resolver reads), so a subsequent relay pass
// finds no mapping and stops re-emitting the per-poll drift/skip WARN. A
// later legitimate re-registration must still repopulate both maps.
#[test]
fn evict_dead_tmux_mirror_drops_runtime_and_channel_then_allows_reregister() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    let tmux = "AgentDesk-claude-adk-cc-t1504468805772902471";
    register_tmux_runtime_binding(
        tmux,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: "/tmp/claude-transcript.jsonl".to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: None,
            last_offset: 12,
            relay_last_offset: None,
        },
    );
    register_tmux_channel(tmux, 1_504_468_805_772_902_471);
    assert!(runtime_binding_for_tmux_session(tmux).is_some());
    assert_eq!(
        owner_channel_for_tmux_session(tmux),
        Some(1_504_468_805_772_902_471)
    );

    // Eviction removes both mirror maps and reports the change once.
    assert!(evict_dead_tmux_mirror(tmux));
    assert!(
        runtime_binding_for_tmux_session(tmux).is_none(),
        "runtime binding gone → relay loop no longer iterates the dead session"
    );
    assert_eq!(
        owner_channel_for_tmux_session(tmux),
        None,
        "channel mirror gone → drift-alert resolver finds no mapping"
    );
    // Idempotent: a second eviction reports no change (single bounded incident).
    assert!(!evict_dead_tmux_mirror(tmux));
    assert!(!evict_dead_tmux_mirror("   "));

    // A later legitimate re-registration repopulates both maps (session came back).
    register_tmux_runtime_binding(
        tmux,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: "/tmp/claude-transcript.jsonl".to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: None,
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    register_tmux_channel(tmux, 1_504_468_805_772_902_471);
    assert!(runtime_binding_for_tmux_session(tmux).is_some());
    assert_eq!(
        owner_channel_for_tmux_session(tmux),
        Some(1_504_468_805_772_902_471)
    );
}

#[test]
fn prompt_anchor_is_consumed_for_matching_tmux_and_channel() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    record_prompt_anchor("Claude", "tmux-anchor", 42, 9001);

    assert_eq!(
        take_prompt_anchor_for_response("claude", "tmux-anchor", 43),
        None
    );
    assert_eq!(
        take_prompt_anchor_for_response("claude", "tmux-anchor", 42),
        Some(TuiPromptAnchor {
            channel_id: 42,
            message_id: 9001,
        })
    );
    assert_eq!(
        take_prompt_anchor_for_response("claude", "tmux-anchor", 42),
        None
    );
}

// #3174: the narrow ordering race — the watcher's lease-gated completion
// fires BEFORE this turn's `record_prompt_anchor` lands (the provider
// committed terminal output inside the `notify-post + ⏳-add` window). The
// anchor-less completion must NOT silently drop the ⏳; it records a deferred
// marker that the SAME turn's late anchor record drains.
//
// This reproduces the EXACT ordering: completion-before-anchor. Before the
// fix `take_deferred_anchor_completion` did not exist and the anchor-less
// completion had nowhere to defer to — the ⏳ was stranded (no later pass,
// because the lease that gated the completion is cleared after delivery).
#[test]
fn deferred_anchor_completion_reconciles_when_anchor_recorded_after_completion() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    // 1) Watcher's lease-gated completion runs; the anchor for THIS turn is
    //    not recorded yet (notify-post + ⏳-add still in flight), so the
    //    anchor lookup the completion does returns None.
    assert_eq!(
        prompt_anchor_for_response("claude", "tmux-anchor", 42),
        None,
        "anchor must not exist yet at completion time (the race window)"
    );
    // The anchor-less completion records a deferred marker (stamped with
    // THIS turn's lease generation) instead of dropping the ⏳.
    let turn_gen = 7_u64;
    record_deferred_anchor_completion("Claude", "tmux-anchor", 42, turn_gen);

    // 2) The late `record_prompt_anchor` lands for the SAME turn. Its site
    //    drains the deferred marker → the relay finishes the ⏳ → ✅ swap.
    record_prompt_anchor("Claude", "tmux-anchor", 42, 9001);
    assert!(
        take_deferred_anchor_completion("claude", "tmux-anchor", turn_gen),
        "late anchor record must drain the deferred completion marker"
    );
    // The anchor is present so the relay's completion can act on it.
    assert_eq!(
        prompt_anchor_for_response("claude", "tmux-anchor", 42),
        Some(TuiPromptAnchor {
            channel_id: 42,
            message_id: 9001,
        }),
    );
    // The marker is single-shot: a second drain is a no-op.
    assert!(
        !take_deferred_anchor_completion("claude", "tmux-anchor", turn_gen),
        "deferred marker must be consumed exactly once"
    );
}

// #3174 codex P1 (turn-identity isolation): a deferred marker stamped with
// one turn's lease generation must NOT be drained by a DIFFERENT turn on the
// SAME provider/tmux. Without the generation stamp the `(provider, tmux)` key
// alone would let a newer turn within the marker TTL cross-consume the
// previous turn's marker and complete the wrong turn's ⏳ → ✅.
#[test]
fn deferred_anchor_completion_is_not_cross_consumed_by_a_different_turn_same_key() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    // Turn A's anchor-less completion records a marker stamped gen=100.
    let turn_a_gen = 100_u64;
    record_deferred_anchor_completion("claude", "tmux-shared", 42, turn_a_gen);

    // A NEWER turn B on the SAME provider/tmux records its own lease (a
    // different, higher generation) and lands its anchor first. Its drain
    // must NOT consume turn A's marker — generations differ.
    let turn_b_gen = 101_u64;
    assert!(
        !take_deferred_anchor_completion("claude", "tmux-shared", turn_b_gen),
        "a newer turn must not cross-consume the previous turn's deferred marker"
    );
    // peek also reports it as not-present for turn B's identity.
    assert!(
        !deferred_anchor_completion_present_for_turn("claude", "tmux-shared", turn_b_gen),
        "peek must not match a different turn's generation"
    );

    // Turn A's own late anchor record (its matching generation) DOES drain it.
    assert!(
        deferred_anchor_completion_present_for_turn("claude", "tmux-shared", turn_a_gen),
        "peek must match the owning turn's generation"
    );
    assert!(
        take_deferred_anchor_completion("claude", "tmux-shared", turn_a_gen),
        "the owning turn's anchor record must drain its own marker"
    );
}

#[test]
fn ssh_direct_observation_marker_is_set_on_publish_and_cleared_with_anchor() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    // No observation yet → the bypass signal must stay false so the
    // post-terminal suppress guard keeps catching ghost output.
    assert!(!is_ssh_direct_observation_pending("claude", "tmux-direct"));

    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-direct", "echo direct"),
        PromptObservation::PublishedSshDirect
    );
    // observe → marker is set immediately, before the relay subscriber
    // has even started its Discord notify await. This closes the race
    // window where a very fast TUI response would otherwise hit the
    // watcher with no anchor and get suppressed.
    assert!(is_ssh_direct_observation_pending("claude", "tmux-direct"));

    // Other (provider, tmux) pairs must not see the marker — cc/cdx
    // running side-by-side must not cross-bypass.
    assert!(!is_ssh_direct_observation_pending("codex", "tmux-direct"));
    assert!(!is_ssh_direct_observation_pending("claude", "tmux-other"));

    // Consuming the full anchor (i.e., response delivered to Discord)
    // also clears the pre-anchor marker so subsequent ghost output is
    // again subject to the suppress guard.
    let anchor = TuiPromptAnchor {
        channel_id: 77,
        message_id: 4242,
    };
    record_prompt_anchor(
        "claude",
        "tmux-direct",
        anchor.channel_id,
        anchor.message_id,
    );
    assert!(clear_prompt_anchor_for_response(
        "claude",
        "tmux-direct",
        anchor
    ));
    assert!(!is_ssh_direct_observation_pending("claude", "tmux-direct"));
}

/// A running turn's input opens with `[User:` yet is never a new turn's relay echo or a machine
/// event, whatever its body quotes.
#[test]
fn an_inject_header_is_neither_a_relayed_prompt_nor_a_machine_event() {
    use crate::services::tui_input::human_frame::{history, plain_inject};
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let transcript = tempfile::NamedTempFile::new().unwrap();
    let inject = |nonce: &str, body: &str| {
        let frame = plain_inject("", "100000000000000072", "0hbujang", nonce, body);
        let who = ("claude", "inject-pane", nonce, "100000000000000072");
        history::register(who, transcript.path(), 0, &frame).unwrap();
        frame
    };
    let quoting = inject("abcdef12", "see [User: bob (ID: 5)] above");
    assert!(!is_discord_relayed_user_prompt(&quoting));
    let xml = "<subagent_notification>{\"status\":{\"completed\":\"x\"}}</subagent_notification>";
    assert!(!is_user_prefixed_subagent_notification_machine_event(
        &inject("0123abcd", xml)
    ));
}

#[test]
fn observe_skips_discord_relayed_user_line_without_ledger_3527() {
    // #3527: a re-observed `[User:]` relay line WITHOUT a discord-originated
    // ledger entry (simulating a quiescence-timeout re-observation after the
    // entry was consumed/expired) must NOT publish an SSH-direct turn and must
    // not record an ExternalInput lease — otherwise it posts a spurious 직접
    // 주입 notice + orphan placeholder panel.
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    assert_eq!(
        observe_prompt_by_tmux(
            "claude",
            "tmux-3527",
            "[User: 0hbujang (ID: 343742347365974026)] A부턱ㄱ"
        ),
        PromptObservation::Ignored
    );
    assert!(
        !external_input_relay_lease_present("claude", "tmux-3527", 42),
        "a [User:] relay re-observation must not create an ExternalInput lease (#3527)"
    );
}

#[test]
fn observe_publishes_user_prefixed_subagent_notification_machine_event_3818() {
    // #3818 regression: Codex subagent completions can be wrapped by
    // Provider Session Reuse and the Discord author prefix before the TUI
    // observer sees them. The #3527 self-relay filter must not swallow these
    // terminal machine events, or the card renderer never gets a chance to
    // hide the raw XML envelope from Discord.
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let prompt = "[Provider Session Reuse]\n\
The prior authoritative Discord, role, and tool instructions already present in this \
Codex thread still apply. Treat only this turn's user request, reply context, uploaded \
files, and memory recall below as new actionable input.\n\n\
[User: 0hbujang (ID: 343742347365974026)] No response requested.\n\
<subagent_notification>{\"agent_path\":\"/tmp/private\",\"status\":{\"completed\":\"Review complete.\"}}</subagent_notification>";

    assert_eq!(
        observe_prompt_by_tmux("codex", "tmux-3818", prompt),
        PromptObservation::PublishedSshDirect,
        "start-anchored subagent_notification must bypass the [User:] duplicate filter"
    );
    assert!(clear_external_input_relay_lease("codex", "tmux-3818", 42));

    let chrome_before_user = "[Provider Session Reuse]\n\
The prior authoritative Discord, role, and tool instructions already present in this \
Codex thread still apply. Treat only this turn's user request, reply context, uploaded \
files, and memory recall below as new actionable input.\n\n\
No response requested.\n\
[User: 0hbujang (ID: 343742347365974026)] \
<subagent_notification>{\"agent_path\":\"/tmp/private\",\"status\":{\"completed\":\"Review complete.\"}}</subagent_notification>";
    assert_eq!(
        observe_prompt_by_tmux("codex", "tmux-3818-chrome-first", chrome_before_user),
        PromptObservation::PublishedSshDirect,
        "TUI chrome before the Discord author prefix must not re-enable the [User:] duplicate filter"
    );
    assert!(clear_external_input_relay_lease(
        "codex",
        "tmux-3818-chrome-first",
        42
    ));
}

/// Watcher-style no-clobber: turn-1 snapshots the lease generation G1 before its
/// awaited send; turn-2 records a NEWER same-key lease G2 during that send; turn-1
/// then clears BY G1 — which must NOT remove turn-2's G2 lease. The snapshot is taken
/// from a single `external_input_relay_lease` read (the watcher derives both the
/// presence bool and the generation from that one atomic read).
#[test]
fn watcher_snapshot_generation_clear_preserves_newer_same_key_lease() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    // turn-1 records & the watcher snapshots its generation BEFORE the awaited send.
    record_external_input_relay_lease("codex", "tmux-watch", Some(7));
    let g1 = external_input_relay_lease("codex", "tmux-watch", 7)
        .map(|lease| lease.generation)
        .expect("turn-1 generation snapshot");

    // turn-2 records a NEWER same-key lease while turn-1's send is in flight.
    record_external_input_relay_lease("codex", "tmux-watch", Some(7));
    let g2 = external_input_relay_lease("codex", "tmux-watch", 7)
        .map(|lease| lease.generation)
        .expect("turn-2 generation");
    assert_ne!(
        g1, g2,
        "the newer same-key lease must get a distinct generation"
    );

    // turn-1's post-send clear BY G1 must be a no-op (G1 != current G2).
    assert!(
        !clear_external_input_relay_lease_if_generation_matches("codex", "tmux-watch", 7, g1),
        "clear by the stale G1 snapshot must not match the current G2 lease"
    );
    assert_eq!(
        external_input_relay_lease("codex", "tmux-watch", 7).map(|lease| lease.generation),
        Some(g2),
        "turn-2's lease must survive turn-1's stale-snapshot clear (no clobber)"
    );
}

/// The lease fence runs nothing for another channel's lease, keeps the lease when the
/// operation fails and clears it only after the operation succeeds.
#[test]
fn external_lease_fence_preserves_failure_and_clears_success() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_state();
    let other = record_external_input_turn_lease(
        "claude",
        "fence-cas",
        ExternalInputRelayLease::unassigned(Some(43)),
    );
    let rejected = || -> Result<(), ()> { panic!("mismatch must not run callback") };
    for expected in [None, Some(&other)] {
        let result = with_external_input_relay_lease_if_matches(
            "claude",
            "fence-cas",
            42,
            expected,
            rejected,
        );
        assert_eq!(result, None);
    }
    assert_eq!(
        external_input_relay_lease("claude", "fence-cas", 43),
        Some(other)
    );
    let lease = record_external_input_turn_lease(
        "codex",
        "fence-result",
        ExternalInputRelayLease::unassigned(None),
    );
    let run = |operation: fn() -> Result<u8, &'static str>| {
        with_external_input_relay_lease_if_matches(
            "codex",
            "fence-result",
            42,
            Some(&lease),
            operation,
        )
    };
    assert_eq!(run(|| Err("unlink failed")), Some(Err("unlink failed")));
    assert_eq!(
        external_input_relay_lease("codex", "fence-result", 42),
        Some(lease.clone())
    );
    assert_eq!(run(|| Ok(7)), Some(Ok(7)));
    assert_eq!(
        external_input_relay_lease("codex", "fence-result", 42),
        None
    );
}

#[test]
fn merged_draft_does_not_suppress_pending_discord_prompt() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    record_discord_originated_prompt("codex", "tmux-b", "[TUI-REL-OLD] respond with marker");

    assert_eq!(
        observe_prompt_by_tmux(
            "codex",
            "tmux-b",
            "[TUI-REL-OLD] respond with marker [TUI-REL-NEW] respond with marker",
        ),
        PromptObservation::PublishedSshDirect
    );
}

#[test]
fn removed_prompt_after_submit_failure_publishes_as_direct_input() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    record_discord_originated_prompt("codex", "tmux-b", "failed submit");
    remove_discord_originated_prompt("codex", "tmux-b", "failed submit");

    assert_eq!(
        observe_prompt_by_tmux("codex", "tmux-b", "failed submit"),
        PromptObservation::PublishedSshDirect
    );
}

#[test]
fn publishes_unmatched_prompt() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-a", "typed over ssh"),
        PromptObservation::PublishedSshDirect
    );
    assert!(
        external_input_relay_lease_present("claude", "tmux-a", 42),
        "prompt observation creates a relay lease before Discord notification/anchor succeeds"
    );
    assert!(clear_external_input_relay_lease("claude", "tmux-a", 42));
    assert!(!external_input_relay_lease_present("claude", "tmux-a", 42));
}

#[test]
fn local_compact_entry_id_is_recorded_only_after_a_successful_note_delivery() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let now = Utc::now();

    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            "tmux-local-compact",
            "/compact",
            Some("compact-entry-1"),
            now,
        ),
        PromptObservation::PublishedSshDirect,
    );
    // This test deliberately has no subscriber. A broadcast miss, absent
    // owner/channel/http, or Discord send error never calls the delivery
    // acknowledgement helper, so an exact later replay must still publish.
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            "tmux-local-compact",
            "/compact",
            Some("compact-entry-1"),
            now,
        ),
        PromptObservation::PublishedSshDirect,
        "without a confirmed note delivery, an exact local entry replay is not suppressed"
    );

    // The relay calls this only from the successful `channel.say` branch.
    record_local_only_entry_id_after_note_delivery(&ObservedTuiPrompt {
        provider: "claude".to_string(),
        tmux_session_name: "tmux-local-compact".to_string(),
        prompt: "/compact".to_string(),
        source_event_id: Some("compact-entry-1".to_string()),
        observed_at: now,
        external_input_lease_generation: EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
        ssh_direct_observation_generation: SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
        hook_prompt_id: None,
        row_prompt_id: None,
        native_turn_id: None,
        steer_echo: false,
        hosted_source: None,
    });
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            "tmux-local-compact",
            "/compact",
            Some("compact-entry-1"),
            now,
        ),
        PromptObservation::SuppressedReplayedEntry,
        "only a successfully delivered note records the exact local entry identity"
    );
    assert!(!external_input_relay_lease_present(
        "claude",
        "tmux-local-compact",
        42
    ));
    assert!(!is_ssh_direct_observation_pending(
        "claude",
        "tmux-local-compact"
    ));
}

#[test]
fn task_notification_is_status_only_and_next_prompt_keeps_lease_free() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let task =
        "<task-notification><status>killed</status><task-id>stop-1</task-id></task-notification>";
    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-stop-task", task),
        PromptObservation::PublishedTaskNotification
    );
    assert!(
        !external_input_relay_lease_present("claude", "tmux-stop-task", 42),
        "killed task status must not create an external-input lease"
    );
    assert!(!is_ssh_direct_observation_pending(
        "claude",
        "tmux-stop-task"
    ));
    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-stop-task", "the next real prompt"),
        PromptObservation::PublishedSshDirect
    );
    assert!(external_input_relay_lease_present(
        "claude",
        "tmux-stop-task",
        42
    ));
}

#[test]
fn ignores_claude_interrupt_marker_without_relay_lease() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-stop", "[Request interrupted by user]"),
        PromptObservation::Ignored
    );
    assert!(
        !external_input_relay_lease_present("claude", "tmux-stop", 42),
        "a stop-control transcript marker must not create an SSH-direct relay lease"
    );
}

#[test]
fn codex_distinct_message_entry_ids_publish_distinct_direct_prompts() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let first = serde_json::json!({
        "type": "response_item",
        "id": "codex-turn-container",
        "payload": {
            "id": "codex-message-entry-1",
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_text", "text": "first direct prompt" }]
        }
    });
    let second = serde_json::json!({
        "type": "response_item",
        "id": "codex-turn-container",
        "payload": {
            "id": "codex-message-entry-2",
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_text", "text": "second direct prompt" }]
        }
    });
    let (first_prompt, first_entry_id) =
        extract_codex_rollout_user_prompt_with_entry_id(&first).expect("first codex prompt");
    let (second_prompt, second_entry_id) =
        extract_codex_rollout_user_prompt_with_entry_id(&second).expect("second codex prompt");
    assert_eq!(first_entry_id.as_deref(), Some("codex-message-entry-1"));
    assert_eq!(second_entry_id.as_deref(), Some("codex-message-entry-2"));

    let now = Utc::now();
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "codex",
            "tmux-codex-distinct-ids",
            &first_prompt,
            first_entry_id.as_deref(),
            now,
        ),
        PromptObservation::PublishedSshDirect
    );
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "codex",
            "tmux-codex-distinct-ids",
            &second_prompt,
            second_entry_id.as_deref(),
            now,
        ),
        PromptObservation::PublishedSshDirect,
        "distinct Codex message item ids must not collapse separate direct prompts \
         even when the top-level response_item id is shared"
    );
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "codex",
            "tmux-codex-distinct-ids",
            &first_prompt,
            first_entry_id.as_deref(),
            now,
        ),
        PromptObservation::SuppressedReplayedEntry,
        "only the exact already-relayed Codex message item id is replay-suppressed"
    );
}

fn codex_user_record(texts: &[&str], kinds: Option<&[&str]>) -> serde_json::Value {
    let content: Vec<_> = texts
        .iter()
        .map(|text| serde_json::json!({ "type": "input_text", "text": text }))
        .collect();
    let mut payload = serde_json::json!({ "type": "message", "role": "user", "content": content });
    if let Some(kinds) = kinds {
        payload["internal_chat_message_metadata_passthrough"] =
            serde_json::json!({ "content_item_kinds": kinds });
    }
    serde_json::json!({ "type": "response_item", "payload": payload })
}

/// Codex writes AGENTS.md instructions with its environment as a user record before the prompt;
/// only that exact record is context, never a typed input that looks like it.
#[test]
fn codex_agents_md_context_record_is_not_a_user_prompt() {
    let agents =
        "# AGENTS.md instructions\n\n<INSTRUCTIONS>\n# Global\n\n- dummy rule\n</INSTRUCTIONS>";
    let nested =
        "# AGENTS.md instructions for /tmp/project\n\n<INSTRUCTIONS>\nnested rule\n</INSTRUCTIONS>";
    let env = "<environment_context>\n  <cwd>/tmp/project</cwd>\n</environment_context>";
    let typed = "[User: tester (ID: 1)] first prompt after clear";
    let (doc, ctx, text) = (
        "agents_md.instructions",
        "environments.environment_context",
        "user.text",
    );
    let context = [
        // Named items decide even where the text shape alone would not.
        (vec![agents, env], Some(vec![doc, ctx])),
        (vec![agents, nested, env], Some(vec![doc, doc, ctx])),
        // Writers without item kinds are known by the exact text shape.
        (vec![agents, env], None),
        (vec![nested], None),
    ];
    for (texts, kinds) in context {
        let record = codex_user_record(&texts, kinds.as_deref());
        assert_eq!(extract_codex_rollout_user_prompt(&record), None, "{record}");
    }
    let joined = format!("{agents}\n{env}");
    let inputs = [
        (vec![typed], Some(vec![text])),
        (vec![joined.as_str()], Some(vec![text])),
        (vec![agents, typed], Some(vec![doc, text])),
        (vec![agents, env, typed], None),
        (vec![agents, "and my question"], None),
        (
            vec!["# AGENTS.md instructions\n\nplease review my AGENTS.md"],
            None,
        ),
        (
            vec!["# AGENTS.md instructions\n<INSTRUCTIONS>\nx\n</INSTRUCTIONS>"],
            None,
        ),
        (
            vec!["# AGENTS.md instructions for\n\n<INSTRUCTIONS>\nx\n</INSTRUCTIONS>"],
            None,
        ),
    ];
    for (texts, kinds) in inputs {
        let record = codex_user_record(&texts, kinds.as_deref());
        assert_eq!(
            extract_codex_rollout_user_prompt(&record),
            Some(texts.join("\n")),
            "{record}"
        );
    }
}

// Live #3304 reproduction. The duplicate did NOT come from the isMeta
// skill-expansion entry (that is already filtered to None below): the two
// observation paths see ASYMMETRIC text for one submission — the hook path
// records the raw `/loop <args>` invocation echo a ScheduleWakeup writes
// into the terminal, while the idle transcript relay later extracts the
// string-content `<command-*>` wrapper entry. Before the slash canonical
// key their fuzzy keys diverged and the wrapper published a second
// synthetic turn (2026-06-11 05:15 incident).
#[test]
fn suppresses_transcript_command_xml_after_raw_invocation_echo() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let command_args = "매 주기마다: (1) sonnet 모델 서브에이전트를 스폰해 \
        **adk-cc 채널(1479671298497183835)만** 조사시키고 보고받는다";

    // 1st observation (hook path): raw invocation echo, published normally.
    let invocation_echo = format!("/loop {command_args}");
    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-loop", &invocation_echo),
        PromptObservation::PublishedSshDirect
    );

    // 2nd observation (idle transcript relay): the same submission as a
    // command-XML wrapper. Without the slash canonical key this fuzzy-
    // mismatched the echo and published a duplicate synthetic turn.
    let wrapper = format!(
        "<command-message>loop</command-message>\n\
         <command-name>/loop</command-name>\n\
         <command-args>{command_args}</command-args>"
    );
    let command_json = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": wrapper,
        },
        "timestamp": "2026-06-10T20:15:20.334Z",
    });
    let prompt = extract_claude_transcript_user_prompt(&command_json).expect("command prompt");
    assert_eq!(
        observe_prompt_by_tmux("claude", "tmux-loop", &prompt),
        PromptObservation::SuppressedRecentDuplicate,
        "#3304: the XML wrapper form must attribute to the raw invocation echo"
    );

    // The isMeta:true skill-expansion entry is machine context and never
    // reaches dedupe at all (pre-existing filter, unrelated to the bug).
    let skill_expansion_json = serde_json::json!({
        "type": "user",
        "isMeta": true,
        "message": {
            "role": "user",
            "content": [{
                "type": "text",
                "text": format!(
                    "# /loop — schedule a recurring or self-paced prompt\n\n\
                     Parse the input below into `[interval] <prompt…>` and schedule it.\n\n\
                     ## Input\n\n{command_args}"
                ),
            }],
        },
        "timestamp": "2026-06-10T20:15:20.334Z",
    });
    assert_eq!(
        extract_claude_transcript_user_prompt(&skill_expansion_json),
        None,
        "Claude records slash-command skill expansion as isMeta=true machine context"
    );
}

#[test]
fn ignores_qwen_tool_result_user_messages() {
    let json = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "content": "done",
                "is_error": false
            }]
        }
    });

    assert_eq!(extract_qwen_jsonl_user_prompt(&json), None);
}

// ----------------------------------------------------------------------
// #3540: stable JSONL entry-id (uuid) dedup — root-cause prevention of the
// phantom synthetic inflight on watermark reset / jsonl head rotation.
// ----------------------------------------------------------------------

/// #3540: the SAME entry uuid observed twice (the watermark-reset re-scan)
/// publishes once and is then suppressed by IDENTITY — so the second sighting
/// never mints a synthetic turn. This is the bound the 30s content window
/// could not provide.
#[test]
fn replayed_entry_id_is_suppressed_on_second_observe() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let now = Utc::now();

    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            "tmux-3540",
            "deploy to make=live",
            Some("uuid-A"),
            now,
        ),
        PromptObservation::PublishedSshDirect,
        "first sighting of a fresh entry relays normally"
    );
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            "tmux-3540",
            "deploy to make=live",
            Some("uuid-A"),
            now,
        ),
        PromptObservation::SuppressedReplayedEntry,
        "the SAME entry uuid re-encountered (watermark reset / head rotation) \
         is suppressed by identity — no phantom synthetic inflight (#3540)"
    );
}

/// #3540 regression guard (#3459/#3303): a genuinely NEW prompt carries a NEW
/// uuid (Claude Code issues one at type time), so it is NEVER suppressed by
/// the entry-id ledger — missed-prompt regression cannot recur.
#[test]
fn new_entry_id_is_never_suppressed() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let now = Utc::now();

    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            "tmux-3540",
            "first prompt",
            Some("uuid-1"),
            now,
        ),
        PromptObservation::PublishedSshDirect
    );
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            "tmux-3540",
            "second prompt",
            Some("uuid-2"),
            now,
        ),
        PromptObservation::PublishedSshDirect,
        "a distinct entry uuid carrying distinct content is a distinct \
         submission — always relayed (#3459/#3303 missed-prompt regression \
         guard). The entry-id ledger only suppresses a RE-ENCOUNTER of the \
         EXACT same uuid; a new uuid never collides."
    );
    // A THIRD distinct prompt under a THIRD uuid also relays — the ledger
    // does not accumulate false suppressions across genuinely new prompts.
    assert_eq!(
        observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            "tmux-3540",
            "third prompt",
            Some("uuid-3"),
            now,
        ),
        PromptObservation::PublishedSshDirect,
        "each genuinely new prompt (new uuid + new content) keeps relaying"
    );
}

/// #3885 follow-up: a long streaming turn's prompt anchor must survive past
/// the legacy 30min purge so the bridge same-input correlation peek still
/// resolves mid-stream (and the #3885 no-response requeue does NOT re-fire a
/// duplicate). An anchor aged beyond the new 4h ceiling is still purged so the
/// idle-pane bound stays bounded. Decoupled from the relayed-entry ledger,
/// which keeps the 30min `PROMPT_ANCHOR_TTL`.
#[test]
fn prompt_anchor_survives_long_streaming_turn_past_legacy_30min_ttl() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    let tmux = "tmux-3885-longstream";
    let channel = 7777_u64;
    let streaming_msg = 8_888_u64;

    // An anchor stamped at submit for a turn that has now been streaming 31min
    // (> the legacy 30min purge, < the new 4h ceiling) must STILL resolve.
    record_prompt_anchor_aged_for_tests(
        "claude",
        tmux,
        channel,
        streaming_msg,
        Duration::from_secs(31 * 60),
    );
    assert_eq!(
        prompt_anchor_for_response("claude", tmux, channel),
        Some(TuiPromptAnchor {
            channel_id: channel,
            message_id: streaming_msg,
        }),
        "anchor for a 31min-streaming turn must survive the legacy 30min purge"
    );
    // Sanity: that age is past the OLD 30min TTL (so the win is real) but
    // within the NEW 4h ceiling.
    assert!(Duration::from_secs(31 * 60) > PROMPT_ANCHOR_TTL);
    assert!(Duration::from_secs(31 * 60) < PROMPT_ANCHOR_SUBMIT_TTL);

    // Beyond the 4h ceiling the anchor is purged (bounded idle-pane lifetime).
    record_prompt_anchor_aged_for_tests(
        "claude",
        tmux,
        channel,
        streaming_msg,
        PROMPT_ANCHOR_SUBMIT_TTL + Duration::from_secs(1),
    );
    assert_eq!(
        prompt_anchor_for_response("claude", tmux, channel),
        None,
        "anchor older than PROMPT_ANCHOR_SUBMIT_TTL is purged"
    );
}

/// #3956: re-stamp-on-activity. A turn that streams continuously LONGER than
/// `PROMPT_ANCHOR_SUBMIT_TTL` (4h) must keep a live submit anchor — the watcher
/// calls `touch_prompt_anchor_on_activity` on every observed streamed chunk,
/// advancing `recorded_at` so the anchor never reaches the 4h purge mid-stream.
/// This keeps the #3885 same-input correlation peek resolving for the whole
/// turn (no duplicate-prose requeue), making the correlation TTL-independent.
#[test]
fn streaming_activity_restamps_anchor_so_long_turn_never_loses_it() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();

    let provider = "claude";
    let tmux = "tmux-3956-restamp";
    let channel = 4444_u64;
    let msg = 5_555_u64;

    // The turn has streamed for nearly the whole 4h ceiling.
    record_prompt_anchor_aged_for_tests(
        provider,
        tmux,
        channel,
        msg,
        PROMPT_ANCHOR_SUBMIT_TTL - Duration::from_secs(60),
    );
    // Control: WITHOUT a refresh, a turn that has streamed past the 4h ceiling
    // already loses its anchor (the #3885 residual this fix closes). Pinned on
    // a SEPARATE key so the refreshed-path assertions below are uncontaminated.
    record_prompt_anchor_aged_for_tests(
        provider,
        "tmux-3956-norefresh",
        channel,
        msg,
        PROMPT_ANCHOR_SUBMIT_TTL + Duration::from_secs(1),
    );
    assert_eq!(
        prompt_anchor_for_response(provider, "tmux-3956-norefresh", channel),
        None,
        "without re-stamp, a >4h stream's anchor is purged (the #3885 residual)"
    );

    // Observed streaming activity re-stamps `recorded_at` to ~now.
    assert!(
        touch_prompt_anchor_on_activity(provider, tmux, channel),
        "an existing anchor for this channel is re-stamped on activity"
    );

    // Simulate ANOTHER (4h - 60s) of continuous streaming elapsing AFTER that
    // re-stamp by backdating the refreshed stamp. Because the re-stamp reset the
    // clock, the effective age is now (4h - 60s) < 4h, so the anchor STILL
    // resolves — whereas the un-refreshed control above (~8h wall-age) was purged.
    {
        let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
        state
            .prompt_anchor_by_tmux
            .get_mut(&PromptKey::new(provider, tmux))
            .expect("anchor present after touch")
            .recorded_at =
            state.aged_stamp_for_tests(PROMPT_ANCHOR_SUBMIT_TTL - Duration::from_secs(60));
    }
    assert_eq!(
        prompt_anchor_for_response(provider, tmux, channel),
        Some(TuiPromptAnchor {
            channel_id: channel,
            message_id: msg,
        }),
        "re-stamped anchor survives well past the wall-clock 4h a single stamp would not"
    );

    // Channel-scoped: a touch for a DIFFERENT channel must not refresh this anchor.
    assert!(
        !touch_prompt_anchor_on_activity(provider, tmux, channel + 1),
        "touch is a no-op when the stored anchor's channel does not match"
    );
    // Refresh-only: a touch with no anchor recorded must NOT create one.
    assert!(
        !touch_prompt_anchor_on_activity(provider, "tmux-3956-absent", channel),
        "touch never CREATES an anchor — refresh-on-activity only"
    );
}

// #5264 PR-C: the r2 defect was a stale registry read followed by a *separately*
// locked binding-only write, which leaves marker C paired with binding B. So the
// fence has to linearize the read and the decision with the replacement, not just
// the final insert. `try_with_tmux_source_authority` is a plain `try_lock`, so it
// is refused while this same thread already holds the authority — the probes below
// read `false` exactly when the funnel holds the fence at that point. A build that
// takes the authority only for the write lets the `decide` probe succeed, so this
// test fails if the acquisition is moved after the read.
#[test]
fn reconcile_holds_source_authority_across_read_decision_and_replacement() {
    let name = concat!(
        module_path!(),
        "::reconcile_holds_source_authority_across_read_decision_and_replacement"
    );
    if run_with_private_registry(name) {
        return;
    }
    assert_private_registry_body(name);
    // The authority key follows the runtime root env, so no other test may move it mid-probe.
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let tmux_session_name = "AgentDesk-reconcile-fence";
    let unheld = || {
        crate::services::tmux_common::try_with_tmux_source_authority(tmux_session_name, |_| ())
            .is_some()
    };
    let installed = TuiRuntimeBinding {
        runtime_kind: RuntimeHandoffKind::CodexTui,
        output_path: "installed.jsonl".to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some("installed".to_string()),
        last_offset: 11,
        relay_last_offset: None,
    };
    let replacement = TuiRuntimeBinding {
        output_path: "replacement.jsonl".to_string(),
        session_id: Some("replacement".to_string()),
        ..installed.clone()
    };
    register_tmux_runtime_binding(tmux_session_name, installed.clone());
    assert!(
        unheld(),
        "negative control: the probe must observe an unheld authority before the call"
    );

    let mut observed_read = None;
    let mut held_before_replace = None;
    let returned = reconcile_rehydrated_tmux_runtime_binding(
        "codex",
        tmux_session_name,
        7,
        || held_before_replace = Some(unheld()),
        |read| {
            observed_read = Some((read, unheld()));
            Some((replacement.clone(), true))
        },
    );

    assert_eq!(
        observed_read,
        Some((Some(installed), false)),
        "decide must receive the registered entry with the fence already held"
    );
    assert_eq!(
        held_before_replace,
        Some(false),
        "the replacement must be written under the same held authority"
    );
    assert_eq!(returned.as_ref(), Some(&replacement));
    assert_eq!(
        runtime_binding_for_tmux_session(tmux_session_name).as_ref(),
        Some(&replacement)
    );
    assert!(
        unheld(),
        "the fence must be released once the funnel returns"
    );
}

/// A late withdrawal by an earlier observation keeps a newer reservation of another turn or of the
/// same turn, and a deferred worker settles only the turn handed to it.
#[test]
fn withdrawing_an_earlier_native_reservation_keeps_the_newer_one() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    reset_state();
    let tmux = "AgentDesk-codex-native-reservation";
    let mut rx = subscribe_observed_prompts();
    let mut observe = |prompt: &str, turn: &str| {
        let observation =
            observe_codex_prompt_in_turn_at(tmux, prompt, None, Some(turn), Utc::now());
        let event = std::iter::from_fn(|| rx.try_recv().ok())
            .find(|event| event.tmux_session_name == tmux && event.prompt == prompt);
        (observation, event.expect("observation published"))
    };
    let joined = PromptObservation::JoinedNativeTurn;
    let (_, first) = observe("first input", "turn-1");
    let (_, second) = observe("second input", "turn-2");
    withdraw_unowned_native_turn(&first);
    assert_eq!(observe("steer of the second", "turn-2").0, joined);
    withdraw_unowned_native_turn(&second);
    let (reopened, third) = observe("input after the withdrawal", "turn-2");
    assert_eq!(reopened, PromptObservation::PublishedSshDirect);
    withdraw_unowned_native_turn(&second);
    assert_eq!(
        observe("steer after a stale withdrawal", "turn-2").0,
        joined
    );
    hand_native_turn_to_worker(&third, 7);
    withdraw_unowned_native_turn(&third);
    assert_eq!(observe("steer of the handed turn", "turn-2").0, joined);
    settle_worker_native_turn("codex", tmux, 8, false);
    assert_eq!(observe("steer after another worker", "turn-2").0, joined);
    settle_worker_native_turn("codex", tmux, 7, false);
    assert_eq!(
        observe("input after its worker", "turn-2").0,
        PromptObservation::PublishedSshDirect
    );
}
