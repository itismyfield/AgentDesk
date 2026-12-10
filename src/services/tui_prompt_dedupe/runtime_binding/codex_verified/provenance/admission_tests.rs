use super::*;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_prompt_dedupe::codex_verified::provenance::CodexEpisodeSpan;

/// Each test owns a channel so the process registry is never shared between tests.
fn origin(channel: u64, nonce: &str) -> OwedOrigin {
    let source = SourceId {
        session_id: "native".into(),
        path: "/native/rollout.jsonl".into(),
        dev: 1,
        ino: 2,
    };
    let execution = ExecutionProofRef {
        owner_runtime_root: "/runtime".into(),
        tmux_session: "pane".into(),
        execution_nonce: "execution".into(),
        proof_seq: 3,
        source,
    };
    let episode = TurnEpisodeRef {
        channel_id: channel,
        user_message_id: 10,
        request_owner_id: 8,
        turn_nonce: nonce.into(),
        native_turn_id: "n1".into(),
    };
    let span = CodexEpisodeSpan {
        execution,
        episode,
        delivery_channel_id: channel,
        offset_authority_channel_id: channel,
        generation_mtime_ns: 1,
        start: 0,
        end: Some(10),
    };
    OwedOrigin { span, range: 0..5 }
}

fn token(nonce: &str) -> Arc<CancelToken> {
    Arc::new(CancelToken::from_persisted_turn_nonce(Some(nonce.into())))
}

fn issue(
    origin: &OwedOrigin,
    token: &Arc<CancelToken>,
) -> Result<Arc<EpisodePermissionRecord>, &'static str> {
    let (execution, episode) = (origin.span.execution.clone(), origin.span.episode.clone());
    issue_for_tests(execution, episode, token)
}

struct Ready(u64);

impl Ready {
    fn on(channel: u64) -> Self {
        set_ready_for_tests(channel, true);
        Self(channel)
    }
}

impl Drop for Ready {
    fn drop(&mut self) {
        set_ready_for_tests(self.0, false);
        forget_channel_for_tests(self.0);
    }
}

#[test]
fn one_arc_per_exact_episode_even_when_issued_concurrently_and_a_conflict_never_replaces_it() {
    let _ready = Ready::on(584_601);
    let origin = origin(584_601, "turn");
    let owner = token("turn");
    let issued: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| issue(&origin, &owner).unwrap()))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert!(issued.iter().all(|record| Arc::ptr_eq(record, &issued[0])));
    let restored = token("turn");
    assert_eq!(
        issue(&origin, &restored).err(),
        Some("episode_permit_conflict")
    );
    let found = lookup(&origin).unwrap();
    assert!(
        Arc::ptr_eq(&found, &issued[0]),
        "a conflicting token replaced the record"
    );
    assert_eq!(found.admit(&origin, || "posted"), Ok("posted"));
}
