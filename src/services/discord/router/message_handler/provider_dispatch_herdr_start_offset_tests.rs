//! The first complete timestamp record is the live reader's admitted start, even when metadata
//! exists before that record; settlement must admit the next actor and its real pane input.

use super::live_end::LiveEnd;
use super::*;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};

fn timestamped(mut value: Value, at: chrono::DateTime<chrono::Utc>) -> Value {
    value["timestamp"] = at.to_rfc3339().into();
    value
}

fn records(session: &str, at: chrono::DateTime<chrono::Utc>) -> [Value; 4] {
    [
        timestamped(
            json!({"type":"user", "sessionId":session,
            "message":{"role":"user", "content":"질문"}}),
            at,
        ),
        timestamped(
            json!({"type":"assistant", "sessionId":session,
            "message":{"role":"assistant", "content":[{"type":"text", "text":"답"}]}}),
            at,
        ),
        timestamped(
            json!({"type":"system", "subtype":"turn_duration", "sessionId":session}),
            at,
        ),
        timestamped(
            json!({"type":"system", "subtype":"turn_duration", "sessionId":session}),
            at,
        ),
    ]
}

/// The Enter acknowledgement creates only metadata. The reader's scan then blocks at its poll
/// latch until this test writes the prompt and output, so scheduler timing cannot select the start.
struct Window {
    observed: std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
}

impl Window {
    fn prepare(fx: &Fixture, session: &str, path: &Path) -> Self {
        let (polled, observed) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        crate::services::claude::herdr_turn::start_offset::test_hooks::on_poll_once(
            path,
            Box::new(move || {
                polled.send(()).unwrap();
                wait.recv_timeout(LIMIT)
                    .expect("the provider releases the timestamp-record scan");
            }),
        );
        let meta = json!({"type":"system", "subtype":"init", "sessionId":session});
        let written = path.to_owned();
        fx.rig.on_send(move |params| {
            if params["keys"] == json!(["enter"]) {
                append(&written, std::slice::from_ref(&meta));
            }
        });
        Self { observed, release }
    }

    fn finish(self, fx: &Fixture, session: &str, path: &Path) -> (LiveEnd, Arc<CancelToken>, u64) {
        self.observed
            .recv_timeout(LIMIT)
            .expect("the reader scanned the metadata-only file");
        let expected_start = std::fs::metadata(path).unwrap().len();
        let token = fx.cancel.lock().unwrap().clone();
        let url = &fx.db.as_ref().unwrap().database_url;
        let live = LiveEnd::start(
            url,
            TOKEN,
            (ProviderKind::Claude, CHANNEL, fx.logical()),
            &token,
        );
        append(path, &records(session, chrono::Utc::now()));
        self.release.send(()).unwrap();
        (live, token, expected_start)
    }
}

#[test]
fn a_bound_warm_metadata_window_admits_the_reader_and_second_input_pg() {
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_test_writer()
        .with_max_level(tracing::Level::WARN)
        .try_init();
    let fx = Fixture::new("offset-Warm", None);
    let launcher = Arc::new(Launcher::default());
    let row = fx.store_bound();
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical()).unwrap();
    let session = binding.session_id.unwrap();
    let path = PathBuf::from(binding.output_path);
    append(
        &path,
        &records(&session, chrono::Utc::now() - chrono::Duration::seconds(5)),
    );
    super::live_end::log_source(&fx);
    let window = Window::prepare(&fx, &session, &path);
    let mut live = None;
    let (result, messages) = fx.turn(&row, &fx.ports(&launcher), || {
        live = Some(window.finish(&fx, &session, &path));
    });
    assert_eq!(result, Ok(()), "Warm: {messages:?}");
    let (live, token, expected_start) = live.expect("the turn entered the real reader");
    let starts: Vec<_> = messages
        .iter()
        .filter_map(|message| match message {
            StreamMessage::ClaudeTuiTerminalDone { source_start, .. } => Some(*source_start),
            _ => None,
        })
        .collect();
    live.route();
    let _registry = fx.rig.registry_on_this_thread();
    let completed = live.bridge(&token, messages);
    let inflight = live.row().is_some();
    let held = live.rt.block_on(live.held());
    eprintln!(
        "START_OFFSET_CHAIN source=Warm frame_start={starts:?} replay_start={expected_start} completion={completed:?} inflight={inflight} held={held}"
    );
    assert_eq!(
        completed,
        Some(crate::services::discord::turn_bridge::BridgeCompletionSignal::Finalized),
        "the real reader frame must pass admission and settle"
    );
    assert_eq!(
        starts,
        [expected_start],
        "Warm: actual reader start excludes timestamp-less metadata"
    );
    assert!(!inflight, "Warm: inflight released");
    assert!(!held, "Warm: mailbox token released");
    assert_eq!(
        live.wait_taken().len(),
        1,
        "settlement wakes the queued input once"
    );

    let before_next = fx.rig.sends().len();
    let next = Arc::new(CancelToken::new());
    assert!(
        live.rt
            .block_on(crate::services::discord::mailbox_try_start_turn(
                &live.shared,
                ChannelId::new(CHANNEL),
                next.clone(),
                UserId::new(7),
                MessageId::new(7_145_000_004),
            )),
        "the second intake actor is admitted without clear"
    );
    // The real next executor must submit both paste and Enter; dequeuing alone proves too little.
    fx.rig.on_send(|_| {});
    let (result, _) = fx.turn_on_token(&fx.record(), &fx.ports(&launcher), next, || {
        assert!(wait_for(&fx.finished, "second provider submission", || fx
            .rig
            .sends()
            .len()
            == before_next + 2));
        append(&path, &records(&session, chrono::Utc::now()));
    });
    assert_eq!(result, Ok(()));
    let sends = fx.rig.sends();
    assert_eq!(sends.len(), before_next + 2);
    assert_eq!(sends[before_next..], prompt_sends());
}
