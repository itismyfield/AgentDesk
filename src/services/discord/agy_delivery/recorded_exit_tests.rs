use super::replay::{Progress, Replay};
use super::*;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::agy_delivery::TurnKey;
use crate::services::tui_o::{store::agy_delivery::survey, writer::DeliveryLease};
use std::io::Write;
use std::num::NonZeroU64;
use std::path::PathBuf;
use uuid::Uuid;

impl Replay<'_> {
    pub(super) fn confirmed_bytes(&self) -> usize {
        let end = self.journal.state().receipts.len();
        self.plan.body[..end]
            .last()
            .map_or(0, |piece| piece.source.end)
    }
}

fn lease() -> TurnLease {
    TurnLease {
        key: TurnKey {
            destination: NonZeroU64::new(7).unwrap(),
            id: NonZeroU64::new(100).unwrap(),
            nonce: Uuid::new_v4(),
        },
        revision: NonZeroU64::MIN,
    }
}

struct History(PathBuf, String);

impl History {
    fn posted(&self) -> Vec<String> {
        std::fs::read_to_string(&self.0)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl DeliveryLease for History {
    type Held = ();
    fn try_acquire(&self, _: u64, _: u64) -> Option<()> {
        Some(())
    }
}

impl Projection for History {
    async fn apply(&self, _: TurnLease, _: Effect) -> Result<(), String> {
        Ok(())
    }
    async fn wake_queue(&self, _: TurnLease) -> Result<QueueEvidence, String> {
        Ok(QueueEvidence::CheckedEmpty)
    }
}

impl Transport for History {
    fn bot(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(9)
    }
    async fn check_history_access(&self, _: u64) -> Result<(), String> {
        Ok(())
    }
    async fn history_before(
        &self,
        channel: u64,
        before: Option<NonZeroU64>,
    ) -> Result<Vec<Evidence>, String> {
        let mut messages = vec!["prior".to_owned()];
        messages.extend(self.posted());
        Ok(messages
            .into_iter()
            .enumerate()
            .rev()
            .map(|(i, content)| Evidence {
                id: NonZeroU64::new(1000 + i as u64).unwrap(),
                channel,
                bot: 9,
                content,
            })
            .filter(|e| before.is_none_or(|b| e.id < b))
            .collect())
    }
    async fn post(&self, _: u64, piece: &Piece) -> Post {
        if self.1 == "before" {
            std::process::exit(71)
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)
            .unwrap();
        writeln!(file, "{}", serde_json::to_string(&piece.payload).unwrap()).unwrap();
        if self.1 == "after" {
            std::process::exit(72)
        }
        Post::Created(NonZeroU64::new(1000 + self.posted().len() as u64).unwrap())
    }
}

#[tokio::test(start_paused = true)]
async fn recorded_post_survives_exit_before_send_after_send_and_after_receipt() {
    const ROOT: &str = "ADK_TEST_POST_ROOT";
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    if let Some(root) = std::env::var_os(ROOT) {
        let root = PathBuf::from(root);
        let history = History(
            root.join("history"),
            std::env::var("ADK_TEST_POST_STOP").unwrap(),
        );
        let plan = Plan::sealed_answer_for_test(&root, lease(), Uuid::new_v4(), "answer");
        let mut replay = Replay::recover_recorded(&root, &gate, epoch, &plan).unwrap();
        for _ in 0..4 {
            replay.advance(&history, &history, &history).await.unwrap();
            if replay.confirmed_bytes() > 0 {
                std::process::exit(73)
            }
        }
        panic!("did not reach send");
    }
    for (stop, code) in [("before", 71), ("after", 72), ("receipt", 73)] {
        let root = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(format!(
                "{}::recorded_post_survives_exit_before_send_after_send_and_after_receipt",
                module_path!().split_once("::").unwrap().1
            ))
            .env(ROOT, root.path())
            .env("ADK_TEST_POST_STOP", stop)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(code));
        let history = History(root.path().join("history"), String::new());
        let plan = Plan::restore(&survey(root.path(), 7).unwrap()[0]).unwrap();
        let mut replay = Replay::recover_recorded(root.path(), &gate, epoch, &plan).unwrap();
        for _ in 0..20 {
            match replay.advance(&history, &history, &history).await.unwrap() {
                Progress::More => (),
                Progress::Complete => break,
                Progress::UnconfirmedPost(_) => {
                    tokio::time::advance(
                        crate::services::tui_o::repost::io::probe::evidence::SECOND_PASS_AFTER,
                    )
                    .await
                }
                Progress::Held(reason) => panic!("{reason}"),
            }
        }
        assert_eq!(
            settled_input(root.path(), 7, plan.key.id).unwrap(),
            Some(SettledInput::Reported)
        );
        assert_eq!(
            history.posted(),
            [&plan.body[0].payload, &plan.footer.payload].map(String::as_str)
        );
    }
}

#[test]
fn lost_owner_cannot_discard_or_replace_a_recorded_reservation() {
    let root = tempfile::tempdir().unwrap();
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let (lease, id) = (lease(), Uuid::new_v4());
    let live =
        LiveReplay::reserve_recorded(root.path(), &gate, epoch, lease, (id, &[], None), None)
            .unwrap();
    gate.lost();
    let current = gate.acquired();
    assert!(matches!(live.discard_unsent(), Err(Error::Authority)));
    assert!(
        LiveReplay::open_recorded(root.path(), &gate, current, lease, Uuid::new_v4(), None)
            .is_err()
    );
    LiveReplay::open_recorded(root.path(), &gate, current, lease, id, None)
        .unwrap()
        .discard_unsent()
        .unwrap();
    assert!(unfinished(root.path(), 7).unwrap().is_empty());
}

#[cfg(windows)]
#[test]
fn recorded_storage_rejects_another_owner_and_junctions() {
    use crate::services::platform::open_owned;
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join("kernel32.dll");
    assert!(std::fs::File::open(&system).is_ok());
    assert_eq!(
        open_owned(&system, false, false).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let link = root.path().join("junction");
    let status = std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(&link)
        .arg(outside.path())
        .status()
        .unwrap();
    assert!(status.success());
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    assert!(
        LiveReplay::reserve_recorded(
            &link,
            &gate,
            epoch,
            lease(),
            (Uuid::new_v4(), &[], None),
            None
        )
        .is_err()
    );
    assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
}
