use super::*;
use crate::services::session_host::terminal_choice::{Range, install_ranges};
use crate::services::tui_input::human_frame::history::v2::{
    Source,
    native::{Disposition, EvidenceRegistration, Ticket, frame_hashes},
};
use crate::services::tui_o::writer::actor::native_input::{
    EvidencePort, NativePort, NoticeOwner, ReceiptReply, Snapshot, spawn_native,
};
use crate::services::tui_o::writer::input_facts::native::{
    Observation, Registration, exact_hashes,
};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use serde_json::json;

type Held<'a, T> = std::pin::Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

#[derive(Default)]
struct Inputs {
    registered: std::sync::Mutex<Vec<Registration>>,
    finished: std::sync::Mutex<Vec<(u64, Disposition)>>,
    direct_runs: std::sync::Mutex<Vec<(u64, u64)>>,
}

impl Inputs {
    fn update(&self, ticket: &Ticket, change: impl FnOnce(&mut EvidenceRegistration)) {
        let mut registered = self.registered.lock().unwrap();
        let mut owners = registered.iter_mut();
        let owner = owners.find(|owner| owner.ticket == *ticket).unwrap();
        change(Arc::make_mut(owner));
    }
}

impl EvidencePort for Inputs {
    fn notice_owner(
        &self,
        _: &NoticeOrigin,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<NoticeOwner, String> {
        Ok(NoticeOwner::Injected)
    }

    fn snapshot(&self, _: NoticeOrigin) -> Held<'_, Snapshot> {
        let registrations = self.registered.lock().unwrap().clone().into();
        Box::pin(async move {
            Ok(Snapshot {
                generation: 1,
                registrations,
                registry_revisions: Vec::new(),
                has_open_barrier: false,
            })
        })
    }

    fn receipt(
        &self,
        observed: Observation,
        _: Observation,
        _: NoticeOrigin,
    ) -> Held<'_, ReceiptReply> {
        let receipt = &observed.receipts[0];
        let row = receipt.record().1.to_owned();
        self.update(receipt.identity().1, |owner| owner.receipts.push(row));
        Box::pin(async { Ok(ReceiptReply::Recorded) })
    }

    fn offer(
        &self,
        observed: Observation,
        _: Observation,
        index: usize,
        _: NoticeOrigin,
    ) -> Held<'_, bool> {
        let evidence = &observed.evidence[index];
        let message = evidence.ticket.key.primary().unwrap();
        let ended = (message, evidence.disposition.clone());
        self.finished.lock().unwrap().push(ended);
        self.update(&evidence.ticket, |owner| owner.candidate = false);
        Box::pin(async { Ok(true) })
    }

    fn save_ticketless(
        &self,
        _: &NoticeOrigin,
        runs: Vec<crate::domain::human_input::native_source::TranscriptRange>,
        _: &Arc<tokio::sync::Mutex<u64>>,
    ) -> bool {
        let direct = runs.iter().filter(|run| run.discord.is_none());
        let direct = direct.map(|run| (run.start, run.end));
        self.direct_runs.lock().unwrap().extend(direct);
        true
    }

    fn retry(&self) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

fn start(
    harness: &Harness,
    provider: ShadowProvider,
    bindings: &Arc<FakeBindings>,
    inputs: &Arc<Inputs>,
) -> (watch::Sender<bool>, Actor) {
    let (stop, stopped) = watch::channel(false);
    let config = crate::services::tui_o::writer::WriterConfig {
        enabled: true,
        producer_absent: false,
    };
    let projections = (
        stopped,
        watch::channel(false).0,
        watch::channel(None).0,
        crate::services::tui_o::writer::actor::Owing::default(),
    );
    let inner = inputs.clone() as Arc<dyn EvidencePort>;
    let (writer, bindings) = (harness.writer(), bindings.clone());
    let native = Some(NativePort { inner });
    let task = spawn_native(
        &config,
        None,
        writer,
        provider,
        bindings,
        projections,
        native,
    );
    (stop, task.unwrap())
}

fn input(provider: ShadowProvider, source: &SourceId, message: u64, text: &str) -> Registration {
    let name = match provider {
        ShadowProvider::Claude => "claude",
        ShadowProvider::Codex => "codex",
    };
    let native = Source {
        target: json!({"host": "herdr_core", "owner": "tmux", "execution_nonce": "nonce"}),
        provider: name.into(),
        session_id: source.session_id.clone(),
        transcript: source.path.clone(),
        file: [source.dev, source.ino],
        offset: source.path.metadata().unwrap().len(),
        binding_watermark: None,
    };
    let key = json!({
        "identity": {"primary": message, "sources": [{"message_id": message, "queued_generation": 1}]},
        "attempt": {"nonce": format!("attempt-{message}"), "provider": name, "target": native.target,
            "source": {"kind": "existing", "session_id": native.session_id,
                "transcript": native.transcript, "file": native.file, "offset": native.offset}}});
    Arc::new(EvidenceRegistration {
        namespace: "official-range".into(),
        ticket: Ticket {
            key: key.into(),
            channel_id: CHANNEL,
            source: Some(native),
            owning_episode: None,
            extra: Default::default(),
        },
        frame_hash: frame_hashes(text).remove(0),
        devices: Vec::new(),
        exact_frame_hash: exact_hashes(text).remove(0),
        receipts: Vec::new(),
        candidate: true,
        absorbed_membership: None,
        not_sent: false,
        barrier: None,
    })
}

fn turn(provider: ShadowProvider, id: &str, official: bool) -> Vec<u8> {
    let at = Utc::now().to_rfc3339();
    if provider == ShadowProvider::Claude {
        let prompt = json!({"type": "user", "uuid": format!("in-{id}"), "sessionId": "s1",
            "timestamp": at, "message": {"role": "user", "content": format!("ask {id}")}});
        let mut rows = codex_line(prompt);
        rows.extend(row_at(id, &format!("answer {id}"), Utc::now()));
        if !official {
            let end = json!({"type": "system", "subtype": "turn_duration", "timestamp": at});
            rows.extend(codex_line(end));
        }
        return rows;
    }
    let event = |kind: &str| {
        codex_line(json!({"type": "event_msg", "timestamp": at,
            "payload": {"type": kind, "turn_id": id}}))
    };
    let message = |role: &str, kind: &str, text: String| {
        let content = json!([{"type": kind, "text": text}]);
        let payload = json!({"type": "message", "role": role, "id": format!("{role}-{id}"),
            "content": content, "internal_chat_message_metadata_passthrough": {"turn_id": id}});
        codex_line(json!({"type": "response_item", "timestamp": at, "payload": payload}))
    };
    [
        event("task_started"),
        message("user", "input_text", format!("ask {id}")),
        message("assistant", "output_text", format!("answer {id}")),
        event("task_complete"),
    ]
    .concat()
}

#[tokio::test(start_paused = true)]
async fn inputs_after_each_return_from_the_official_mode_close_their_own_turn() {
    const FIRST: u64 = 1_585_470_000_000_000_001;
    for provider in [ShadowProvider::Claude, ShadowProvider::Codex] {
        let (harness, path, source, bindings) = started(b"");
        if provider == ShadowProvider::Codex {
            let meta = json!({"type": "session_meta", "payload": {"id": "s1"}});
            append(&path, &codex_line(meta));
        }
        let end = || path.metadata().unwrap().len();
        let inputs = Arc::new(Inputs::default());
        let (stop, task) = start(&harness, provider, &bindings, &inputs);
        let (mut ranges, mut sent) = (Vec::<Range>::new(), Vec::new());
        for round in 0..3 {
            if round > 0 {
                ranges.push(Range {
                    conversation: source.session_id.clone(),
                    file: Some(path.canonicalize().unwrap()),
                    from: end(),
                    to: None,
                });
                install_ranges(CHANNEL, ranges.clone());
                append(&path, &turn(provider, &format!("official-{round}"), true));
                polls(5).await;
                ranges.last_mut().unwrap().to = Some(end());
                install_ranges(CHANNEL, ranges.clone());
            }
            for _ in 0..2 {
                let message = FIRST + sent.len() as u64;
                let text = format!("ask {message}");
                let registration = input(provider, &source, message, &text);
                inputs.registered.lock().unwrap().push(registration);
                append(&path, &turn(provider, &message.to_string(), false));
                sent.push(message);
                polls(5).await;
                let closed: Vec<_> = sent
                    .iter()
                    .map(|sent| (*sent, Disposition::Executed))
                    .collect();
                let case = format!("{provider:?} round={round}");
                assert_eq!(*inputs.finished.lock().unwrap(), closed, "{case}");
                let answers: Vec<_> = sent.iter().map(|sent| format!("answer {sent}")).collect();
                assert_eq!(harness.port.posts(), answers, "{case}");
                let replies: Vec<_> = sent.iter().copied().map(Some).collect();
                assert_eq!(*harness.port.reply_to.lock().unwrap(), replies, "{case}");
            }
        }
        halt(stop, task).await;

        let posted = harness.port.posts();
        let last = *sent.last().unwrap();
        inputs.finished.lock().unwrap().clear();
        let stuck = inputs.registered.lock().unwrap().last().unwrap().clone();
        inputs.update(&stuck.ticket, |owner| {
            (owner.candidate, owner.receipts) = (true, Vec::new());
        });
        let (stop, task) = start(&harness, provider, &bindings, &inputs);
        polls(5).await;
        let released = [(last, Disposition::Executed)];
        assert_eq!(*inputs.finished.lock().unwrap(), released, "{provider:?}");
        assert_eq!(harness.port.posts(), posted, "{provider:?}");
        assert_eq!(*inputs.direct_runs.lock().unwrap(), [], "{provider:?}");
        assert_eq!(harness.alarms.taken(), [], "{provider:?}");
        halt(stop, task).await;
        install_ranges(CHANNEL, Vec::new());
    }
}
