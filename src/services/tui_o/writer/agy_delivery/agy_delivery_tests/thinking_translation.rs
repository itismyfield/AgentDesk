use super::*;
use crate::services::agy_acp::relay::output::{Activity, RecordedTerminal, StopReason, TurnOutput};
use crate::services::tui_o::shadow::THINKING_LABEL;
use crate::services::tui_o::store::agy_delivery::{Journal, survey};

const ENGLISH: &str = "Checking the status of the current request.";
const KOREAN: &str = "현재 요청의 상태를 확인합니다.";

struct Recorded {
    root: tempfile::TempDir,
    key: TurnKey,
    lease: TurnLease,
    gate: OwnershipGate,
}

impl Recorded {
    fn new() -> Self {
        let key = TurnKey {
            destination: id(7),
            id: id(100),
            nonce: Uuid::new_v4(),
        };
        let gate = OwnershipGate::default();
        gate.acquired();
        Self {
            root: tempfile::tempdir().unwrap(),
            key,
            lease: TurnLease {
                key,
                revision: id(1),
            },
            gate,
        }
    }

    fn epoch(&self) -> u64 {
        self.gate.current().epoch().unwrap()
    }

    fn dir(&self) -> PathBuf {
        self.root.path().join("o_store/7/agy-delivery")
    }
}

fn output() -> TurnOutput {
    let mut output = TurnOutput::default();
    output.activity.push((0, Activity::Thought(ENGLISH.into())));
    output.body = "final answer".into();
    output
}

fn messages(wire: &Wire) -> Vec<(NonZeroU64, String)> {
    wire.messages
        .lock()
        .unwrap()
        .iter()
        .map(|m| (m.id, m.content.clone()))
        .collect()
}

#[tokio::test]
async fn translated_thought_card_survives_subsequent_capture_and_restart() {
    let f = Recorded::new();
    let root = f.root.path();
    let epoch = f.epoch();
    let execution = Uuid::new_v4();
    let port = Wire::default();
    let mut live =
        LiveReplay::reserve_recorded(root, &f.gate, epoch, f.lease, (execution, &[], None), None)
            .unwrap();
    let mut output = output();
    let en = format!("{THINKING_LABEL}{ENGLISH}");
    let ko = format!("{THINKING_LABEL}{KOREAN}");
    assert_eq!(
        live.capture(root, &output, None).unwrap(),
        [(0, 0, en.clone())]
    );
    live.drain_all(&port, &Delivery).await.unwrap();
    let english = messages(&port);
    assert_eq!(english.len(), 1);
    assert_eq!(english[0].1, en);
    let message = english[0].0;
    let path = f.dir().join("100.json");
    let state: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(state["version"], 5);
    assert!(
        state["live"]["cards"][0]
            .get("translated_payload")
            .is_none()
    );
    drop(live);
    let mut live =
        LiveReplay::open_recorded(root, &f.gate, epoch, f.lease, execution, None).unwrap();
    assert!(live.apply_translation(0, 0, ko.clone()).unwrap());
    live.drain_all(&port, &Delivery).await.unwrap();
    assert_eq!(messages(&port), [(message, ko.clone())]);
    assert!(!live.apply_translation(0, 0, ko.clone()).unwrap());
    output
        .activity
        .push((output.body.len(), Activity::Tool("next".into())));
    assert!(live.capture(root, &output, None).unwrap().is_empty());
    live.drain_all(&port, &Delivery).await.unwrap();
    drop(live);
    let mut live =
        LiveReplay::open_recorded(root, &f.gate, epoch, f.lease, execution, None).unwrap();
    let end = (40, RecordedTerminal::Stop(StopReason::EndTurn));
    assert!(live.capture(root, &output, Some(&end)).unwrap().is_empty());
    live.drain_all(&port, &Delivery).await.unwrap();
    assert_eq!(port.calls.load(Ordering::Relaxed), 1);
    assert_eq!(port.edits.load(Ordering::Relaxed), 1);
    assert_eq!(messages(&port), [(message, ko)]);
}

#[tokio::test]
async fn unconfirmed_english_post_keeps_its_witness_when_translation_arrives() {
    let f = Recorded::new();
    let root = f.root.path();
    let epoch = f.epoch();
    let execution = Uuid::new_v4();
    let port = Wire::default();
    let output = output();
    let ko = format!("{THINKING_LABEL}{KOREAN}");
    let mut live =
        LiveReplay::reserve_recorded(root, &f.gate, epoch, f.lease, (execution, &[], None), None)
            .unwrap();
    live.capture(root, &output, None).unwrap();
    *port.next.lock().unwrap() = Some(Post::Unknown("ack missing".into()));
    assert!(matches!(
        live.advance(0, &port, &Delivery).await.unwrap(),
        Progress::UnconfirmedPost(_)
    ));
    let english = messages(&port);
    assert_eq!(english.len(), 1);
    assert_eq!(english[0].1, format!("{THINKING_LABEL}{ENGLISH}"));
    assert!(live.apply_translation(0, 0, ko.clone()).unwrap());
    drop(live);
    let mut live =
        LiveReplay::open_recorded(root, &f.gate, epoch, f.lease, execution, None).unwrap();
    live.capture(root, &output, None).unwrap();
    assert_eq!(
        live.drain_all(&port, &Delivery).await.unwrap(),
        Progress::Complete
    );
    assert_eq!(messages(&port), [(english[0].0, ko)]);
    assert_eq!(port.calls.load(Ordering::Relaxed), 1);
    assert_eq!(port.edits.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn late_translation_after_seal_is_discarded_without_damage() {
    let f = Recorded::new();
    let root = f.root.path();
    let epoch = f.epoch();
    let execution = Uuid::new_v4();
    let port = Wire::default();
    let mut live =
        LiveReplay::reserve_recorded(root, &f.gate, epoch, f.lease, (execution, &[], None), None)
            .unwrap();
    let output = output();
    live.capture(root, &output, None).unwrap();
    live.drain_all(&port, &Delivery).await.unwrap();
    drop(live);
    let plan = Plan::record(
        Seal {
            steered: Vec::new(),
            key: f.key,
            last_seq: 41,
            terminal: Terminal::Done {
                conversation: f.key.nonce,
                sha256: hash(&output.body),
                body: output.body.clone(),
                split_version: 1,
            },
        },
        None,
        Some("-# 완료".into()),
    )
    .unwrap();
    Journal::live_recorded(root, f.lease, (execution, &[], None), None, false)
        .unwrap()
        .seal(plan.stamp())
        .unwrap();
    let path = f.dir().join("100.json");
    let sealed = std::fs::read(&path).unwrap();
    let mut live =
        LiveReplay::open_recorded(root, &f.gate, epoch, f.lease, execution, None).unwrap();
    assert!(
        !live
            .apply_translation(0, 0, format!("{THINKING_LABEL}{KOREAN}"))
            .unwrap()
    );
    drop(live);
    assert_eq!(std::fs::read(path).unwrap(), sealed);
    assert_eq!(survey(root, 7).unwrap().len(), 1);
    assert!(
        finish_recorded(
            root,
            &f.gate,
            epoch,
            &plan,
            &port,
            &Delivery,
            &Effects::default()
        )
        .await
        .unwrap()
    );
    let contents: Vec<_> = messages(&port).into_iter().map(|(_, text)| text).collect();
    assert_eq!(
        contents,
        [
            format!("{THINKING_LABEL}{ENGLISH}"),
            output.body,
            "-# 완료".into()
        ]
    );
    assert_eq!(port.edits.load(Ordering::Relaxed), 0);
}
