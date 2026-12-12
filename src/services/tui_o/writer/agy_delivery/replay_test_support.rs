use super::*;
use crate::services::cluster::intake_router_hook::owner_record::output::Origin;
use crate::services::tui_o::store::agy_delivery::TurnKey;
use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};
use crate::services::tui_o::writer::DeliveryLease;
use std::path::{Path, PathBuf};

pub struct Scenario {
    root: PathBuf,
    pub plan: Plan,
}

struct Ports;

impl DeliveryLease for Ports {
    type Held = ();
    fn try_acquire(&self, _: u64, _: u64) -> Option<()> {
        Some(())
    }
}

impl Projection for Ports {
    async fn apply(&self, _: TurnLease, _: Effect) -> Result<(), String> {
        panic!("unexpected terminal projection")
    }

    async fn wake_queue(&self, _: TurnLease) -> Result<QueueEvidence, String> {
        panic!("unexpected queue wake")
    }
}

impl Scenario {
    pub fn new(root: &Path, channel: u64, id: u64, body: &str, origin: Option<&Origin>) -> Self {
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root)
            .unwrap()
            .unwrap();
        let at = chrono::Utc::now();
        store
            .begin_fixture_era(&[channel], at, |channel| {
                Ok(Initialized {
                    initial_binding_seq: None,
                    channel,
                    at,
                    sources: vec![],
                    initial_anchor: 0,
                    build_digest: "test".into(),
                    policy_parent: None,
                })
            })
            .unwrap();
        let key = TurnKey {
            destination: channel.try_into().unwrap(),
            id: id.try_into().unwrap(),
            nonce: uuid::Uuid::new_v4(),
        };
        let plan = Plan::derive(
            plan::Seal {
                key,
                last_seq: 8,
                terminal: plan::Terminal::Done {
                    conversation: key.nonce,
                    body: body.into(),
                    sha256: hash(body),
                    split_version: 1,
                },
            },
            origin,
        )
        .unwrap();
        Self {
            root: root.into(),
            plan,
        }
    }

    fn store(&self) -> ChannelStore {
        let store = OStore::existing(&self.root).unwrap();
        store
            .open_channel(
                &store.read_era().unwrap().unwrap(),
                self.plan.key.destination.get(),
            )
            .unwrap()
            .unwrap()
    }

    pub async fn prepare(&self, port: &impl Transport) {
        let mut store = self.store();
        let gate = OwnershipGate::default();
        let lease = TurnLease {
            key: self.plan.key,
            revision: NonZeroU64::MIN,
        };
        let mut replay =
            Replay::open(&mut store, &gate, gate.acquired(), lease, &self.plan).unwrap();
        assert_eq!(
            replay.advance(port, &Ports, &Ports).await.unwrap(),
            Progress::More
        );
    }

    pub async fn advance(&self, port: &impl Transport) -> bool {
        let mut store = self.store();
        let gate = OwnershipGate::default();
        let mut replay = Replay::recover(&mut store, &gate, gate.acquired(), &self.plan).unwrap();
        matches!(
            replay.advance(port, &Ports, &Ports).await.unwrap(),
            Progress::More
        )
    }

    pub fn prepared(&self) -> bool {
        self.state().attempt == Some(Attempt::Prepared)
    }

    pub fn complete(&self) -> bool {
        self.state().ended == Some(Stage::Complete)
    }

    fn state(&self) -> State {
        let mut store = self.store();
        let gate = OwnershipGate::default();
        let replay = Replay::recover(&mut store, &gate, gate.acquired(), &self.plan).unwrap();
        replay.journal.state().clone()
    }
}
