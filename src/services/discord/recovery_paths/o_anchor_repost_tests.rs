//! Committed anchors use their real Discord destination and its saved runtime kind.

use super::restart::{AnchorRepostOutcome, try_recover_anchor_repost};
use super::shared::RecoveryRelayOutcome;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::inflight::{self, InflightTurnState};
use crate::services::discord::outbound::delivery_record;
use crate::services::discord::recovery_engine::o_cut_recorder::{start_watching, start_with};
use crate::services::provider::ProviderKind;
use crate::services::session_host;
use crate::services::tui_o::cutover::test_override::force_channels;
use poise::serenity_prelude::ChannelId;

const CHILD: &str = "ADK_O_ANCHOR_REPOST_CHILD";
const BODY: &str = "ADK-O-anchor-repost-body";

/// Runs the named test in a child whose anchor-repost flag and runtime root are its own.
fn isolated(name: &str) -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let root = tempfile::tempdir().unwrap();
    let qualified = format!("{}::{name}", module_path!().split_once("::").unwrap().1);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &qualified, "--nocapture"])
        .env(CHILD, "1")
        .env("AGENTDESK_RECOVERY_ANCHOR_REPOST", "1")
        .env("AGENTDESK_ROOT_DIR", root.path())
        .env("TMPDIR", root.path())
        .env_remove("DATABASE_URL")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
    false
}

/// A committed row in `destination` whose delivery record, keyed by `owner`, anchors a
/// message in `destination` that the recorder reports as deleted.
fn committed_row(
    destination: u64,
    owner: u64,
    kind: Option<RuntimeHandoffKind>,
) -> InflightTurnState {
    let provider = ProviderKind::Codex;
    let tmux = format!("AgentDesk-codex-o-anchor-{destination}");
    let root = crate::config::runtime_root().unwrap();
    let output = root.join(format!("o-anchor-{destination}.jsonl"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(&output, [b'x'; 200]).unwrap();
    let generation = session_host::session_temp_path(&tmux, "generation");
    std::fs::create_dir_all(std::path::Path::new(&generation).parent().unwrap()).unwrap();
    std::fs::write(&generation, "g").unwrap();
    let generation_mtime_ns =
        crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns(&tmux);
    assert_ne!(generation_mtime_ns, 0);
    let mut state = InflightTurnState::new(
        provider.clone(),
        destination,
        None,
        7,
        destination + 7,
        destination + 8,
        "prompt".to_string(),
        None,
        Some(tmux.clone()),
        Some(output.display().to_string()),
        None,
        150,
    );
    state.turn_start_offset = Some(0);
    state.watcher_owner_channel_id = Some(owner);
    state.runtime_kind = kind;
    state.terminal_delivery_committed = true;
    inflight::save_inflight_state(&state).unwrap();
    delivery_record::record_watcher_owner_channel_context(
        &provider,
        ChannelId::new(destination),
        ChannelId::new(owner),
        &tmux,
    )
    .unwrap();
    delivery_record::write_delivered_frontier(
        &provider,
        owner,
        &tmux,
        delivery_record::DeliveredCommit {
            range: (0, 200),
            generation_mtime_ns,
            attempts: 1,
            panel_msg_id: Some(destination + 9),
            panel_channel_id: Some(destination),
        },
    )
    .unwrap();
    state
}

#[tokio::test(flavor = "current_thread")]
async fn o_delegated_anchor_repost_is_skipped() {
    if !isolated("o_delegated_anchor_repost_is_skipped") {
        return;
    }
    use crate::services::discord::outbound::raw_output::tests as observation;
    let journal = observation::journal().await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let codex = Some(RuntimeHandoffKind::CodexTui);
    // (case, destination, listed channel, recorded kind, expected outcome, Legacy reposts)
    let cases = [
        (
            "listed_destination",
            9_435_110u64,
            9_435_110u64,
            codex,
            AnchorRepostOutcome::NotReposted,
            false,
        ),
        (
            "listed_owner_only",
            9_435_120,
            9_435_121,
            codex,
            AnchorRepostOutcome::NotReposted,
            false,
        ),
        (
            "listed_unknown_kind",
            9_435_130,
            9_435_130,
            None,
            AnchorRepostOutcome::RefusedPreserveRow,
            false,
        ),
        (
            "unlisted_legacy_destination",
            9_435_160,
            9_435_161,
            Some(RuntimeHandoffKind::LegacyTmuxWrapper),
            AnchorRepostOutcome::Relayed(RecoveryRelayOutcome::Delivered),
            true,
        ),
    ];
    for (name, destination, listed, kind, expected, reposts) in cases {
        let owner = destination + 1;
        let state = committed_row(destination, owner, kind);
        let recorder = start_with(destination, true).await;
        let _o = force_channels(&[(listed, RuntimeHandoffKind::CodexTui)]);
        let outcome =
            try_recover_anchor_repost(&recorder.http, &shared, &ProviderKind::Codex, &state, BODY)
                .await;
        let calls = recorder.calls();
        let probe_route = format!("/channels/{destination}/messages/{}", destination + 9);
        assert_eq!(
            calls.iter().any(|call| {
                call.route.starts_with("GET ") && call.route.ends_with(&probe_route)
            }),
            reposts,
            "{name}: only Legacy may probe the recorded destination"
        );
        if !reposts {
            assert!(calls.is_empty(), "{name}: {calls:?}");
        }
        let body_posts = calls
            .iter()
            .filter(|call| {
                call.route.starts_with("POST ")
                    && call
                        .content
                        .as_ref()
                        .is_some_and(|content| content.contains(BODY))
            })
            .count();
        let row = inflight::load_inflight_state_read_only(&ProviderKind::Codex, destination)
            .expect("the committed row stays for the caller's disposition");
        assert_eq!(
            (
                outcome,
                body_posts,
                row.anchor_repost_attempts,
                row.anchor_reposted
            ),
            (expected, usize::from(reposts), u32::from(reposts), reposts),
            "{name}: (outcome, body POSTs, attempts, repost marker)"
        );
    }
    observation::flushed().await;
    let recorded: Vec<serde_json::Value> = std::fs::read_to_string(journal)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|row: &serde_json::Value| row["kind"] == "target")
        .collect();
    assert_eq!(recorded.len(), 2, "only the legacy destination reposts");
    for event in recorded {
        assert_eq!(event["channel"], 9_435_160u64);
        assert_eq!(event["census"]["site"], "W35");
        assert_eq!(event["census"]["output_class"], "RecoveredLegacyBody");
    }
}

/// Skipping a committed TUI anchor leaves the pending adoption available to its normal owner.
#[tokio::test(flavor = "current_thread")]
async fn only_an_anchor_repost_that_posts_ends_a_pending_adoption() {
    use crate::services::tui_o::channel_policy::{Adoption, BodyCheck};
    if !isolated("only_an_anchor_repost_that_posts_ends_a_pending_adoption") {
        return;
    }
    let shared = crate::services::discord::make_shared_data_for_tests();
    let destination = 9_435_150;
    let kind = RuntimeHandoffKind::CodexTui;
    let state = committed_row(destination, destination + 1, Some(kind));
    let _pending =
        crate::services::tui_o::cutover::test_override::force_candidates(&[(destination, kind)]);
    let check = BodyCheck::watch(destination, BODY);
    let recorder = start_watching(destination, check.clone(), true).await;
    let outcome =
        try_recover_anchor_repost(&recorder.http, &shared, &ProviderKind::Codex, &state, BODY)
            .await;
    let shown = recorder.contents();
    check.assert_settled();
    assert_eq!(outcome, AnchorRepostOutcome::NotReposted);
    assert_eq!(check.adoption(), Adoption::Pending, "{shown:?}");
    assert!(
        !shown.iter().any(|content| content.contains(BODY)),
        "{shown:?}"
    );
}
