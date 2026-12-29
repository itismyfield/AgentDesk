use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use chrono::Utc;
use sqlx::PgPool;

use super::admission_tests::{BOT, CHANNEL};
use super::repost_probe::Fake;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::repost::dispatch::{DispatchPermit, RepostWriter};
use crate::services::tui_o::repost::probe::ProbeRead;
use crate::services::tui_o::repost::probe::evidence::RunScope;
use crate::services::tui_o::repost::probe::matcher::ObservedMessage;
use crate::services::tui_o::repost::provenance::ProvenanceLog;
use crate::services::tui_o::repost::runner::{ChannelTurn, RepostHook, Runner, TurnWriter};
use crate::services::tui_o::repost::send::{
    AttemptGuard, BoundedTransport, CreatedMessage, DispatchReport, RepostEnvelope, WireOutcome,
};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
use crate::services::tui_o::store::ledger::{LedgerEntry, LedgerState};
use crate::services::tui_o::store::{ChannelStore, Initialized, OEra, OStore, StoreConfig};

#[path = "backlog_tests.rs"]
mod backlog_tests;

struct Writer {
    store: ChannelStore,
    gate: Arc<OwnershipGate>,
    live: Arc<AtomicBool>,
    source_allowed: Arc<AtomicBool>,
    prepared: usize,
    guards: AtomicUsize,
}

impl Writer {
    fn new(dir: &tempfile::TempDir) -> Self {
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, dir.path())
            .unwrap()
            .unwrap();
        store
            .init_fixture_channel(&Initialized {
                initial_binding_seq: None,
                policy_parent: None,
                channel: CHANNEL,
                sources: Vec::new(),
                initial_anchor: 40,
                build_digest: "d4act".into(),
                at: Utc::now(),
            })
            .unwrap();
        let era = OEra {
            switch_at: Utc::now(),
            initial_channels: vec![CHANNEL],
        };
        let store = store.open_channel(&era, CHANNEL).unwrap().unwrap();
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        Self {
            store,
            gate,
            live: Arc::new(AtomicBool::new(true)),
            source_allowed: Arc::new(AtomicBool::new(true)),
            prepared: 0,
            guards: AtomicUsize::new(0),
        }
    }

    fn posted(&mut self, native: &str, payload: &str, msg_id: u64) {
        let serial = self.store.ledger().next_serial();
        self.settled(
            native,
            payload,
            LedgerEntry::Posted {
                serial,
                msg_id,
                tool_card_members: Vec::new(),
                confirmation: None,
                settled_coord: None,
            },
        );
    }

    fn settled(&mut self, native: &str, payload: &str, outcome: LedgerEntry) {
        let serial = self.store.ledger().next_serial();
        self.store
            .append_ledger(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                reply_to: None,
                summary: None,
                notice_origin: None,
                nonce: None,
                local_retry: None,
                serial,
                unit_key: unit(native),
                piece_index: 0,
                payload: payload.into(),
                anchor_id: self.store.ledger().anchor(),
                epoch: 1,
            })
            .unwrap();
        self.store.append_ledger(outcome).unwrap();
    }
}

impl RepostWriter for Writer {
    type Lease = ();

    async fn settle_open(&mut self) -> bool {
        self.store.ledger().unresolved().is_none()
    }

    fn guard(&self) -> Result<(), String> {
        self.guards.fetch_add(1, Ordering::SeqCst);
        if self.live.load(Ordering::SeqCst) && self.source_allowed.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err("source or turn withdrawn".into())
        }
    }

    fn try_lease(&self) -> Option<Self::Lease> {
        Some(())
    }

    fn gate(&self) -> Arc<OwnershipGate> {
        Arc::clone(&self.gate)
    }

    fn live(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let (live, source) = (Arc::clone(&self.live), Arc::clone(&self.source_allowed));
        Arc::new(move || live.load(Ordering::SeqCst) && source.load(Ordering::SeqCst))
    }

    fn prepare(&mut self, _epoch: u64, _permit: &DispatchPermit) -> Result<(), String> {
        self.prepared += 1;
        Ok(())
    }

    async fn record(&mut self, _report: &DispatchReport) {}
}

impl TurnWriter for Writer {
    fn channel(&self) -> u64 {
        CHANNEL
    }

    fn ledger(&mut self) -> &LedgerState {
        self.store.ledger()
    }

    fn set_live(&self, live: bool) {
        self.live.store(live, Ordering::SeqCst);
    }
}

struct Io {
    reader: Fake,
    posts: Arc<AtomicUsize>,
}

impl Io {
    fn new() -> Self {
        let message = |id, payload: &str| ObservedMessage {
            id,
            channel_id: CHANNEL,
            author_id: BOT,
            content: payload.into(),
            rich_embeds: 0,
            notice: None,
            footers: Vec::new(),
            nonce: None,
        };
        Self {
            reader: Fake::with([message(40, "anchor"), message(900, "permission proof")]),
            posts: Arc::default(),
        }
    }
}

impl ProbeRead for Io {
    fn credentials(&self) -> String {
        self.reader.credentials()
    }

    async fn message(&self, channel: u64, id: u64) -> Result<Option<ObservedMessage>, String> {
        self.reader.message(channel, id).await
    }

    async fn history(
        &self,
        channel: u64,
        before: Option<u64>,
        limit: u8,
    ) -> Result<Vec<ObservedMessage>, String> {
        self.reader.history(channel, before, limit).await
    }
}

impl BoundedTransport for Io {
    fn create(
        &self,
        envelope: &RepostEnvelope,
        guard: AttemptGuard,
    ) -> impl Future<Output = WireOutcome> + Send + 'static {
        let posts = Arc::clone(&self.posts);
        let body = serde_json::to_value(crate::services::chat::outbound::repost::repost_message(
            envelope,
            poise::serenity_prelude::MessageFlags::SUPPRESS_EMBEDS,
        ))
        .unwrap();
        let footer = crate::services::tui_o::repost::send::component_footer(
            &body["components"],
            body["nonce"].as_str(),
        )
        .unwrap();
        async move {
            if let Err(reason) = guard.begin() {
                return WireOutcome::Unsent(reason);
            }
            posts.fetch_add(1, Ordering::SeqCst);
            WireOutcome::Created(CreatedMessage::for_test(
                7_000,
                BOT,
                String::new(),
                vec![footer],
            ))
        }
    }
}

fn unit(native: &str) -> UnitKey {
    UnitKey {
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        native_key: native.into(),
        kind: UnitKind::Body,
    }
}

fn run() -> RunScope {
    RunScope {
        holder: "d4act".into(),
        run: "activation".into(),
        credentials: "creds".into(),
        evidence_generation: 1,
    }
}
