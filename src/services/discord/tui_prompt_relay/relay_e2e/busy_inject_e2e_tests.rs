//! Admitted Discord text offered to a busy Claude TUI pane through production intake: what each
//! injection result leaves, and what a taken message, the gate and commands keep from the pane.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use super::discord_mock::{CHANNEL_ID, USER_ID, user_message};
use super::{ProviderStub, RelayE2eHarness, wait_until};
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::domain::bot_role::UtilityBotRole;
use crate::services::discord::health::{
    InjectPane, claim_kinded, inject_hook, queue_texts, send_meanwhile,
};
use crate::services::discord::inject_disposition::{self as disposition, InjectionOutcome};
use crate::services::discord::router::busy_inject_support as hook;
use crate::services::provider::CancelToken;
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::ActiveTurnKind;

#[path = "busy_inject_turn_mode_e2e_tests.rs"]
mod turn_mode;

const WAIT: Duration = Duration::from_secs(10);
const QUEUE_UNKNOWN: &str = "⚠️ 메시지 큐 저장 중 오류가 감지되어 접수 표시를 생략했어.";
const UNCONFIRMED: &str = "❓ 터미널 입력을 확인하지 못했습니다. 중복이면 무시하세요.";

/// A Discord id of a message sent moments ago, distinct within this process.
fn fresh_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
    let ms = chrono::Utc::now().timestamp_millis() - 5_000 - DISCORD_EPOCH_MS;
    (u64::try_from(ms).expect("after the Discord epoch") << 22)
        | NEXT.fetch_add(1, Ordering::SeqCst)
}

/// A runtime on PostgreSQL with its channel bound, startup recovery done, and placeholders
/// answered at once; the pane and the gate are each scenario's own.
struct Runtime {
    h: RelayE2eHarness,
    _db: TestPostgresDb,
}

async fn runtime() -> Runtime {
    let mut db = None;
    let h = RelayE2eHarness::start_bound_on(async {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        db = Some(fixture);
        pool
    })
    .await;
    h.shared
        .restart
        .reconcile_done
        .store(true, Ordering::SeqCst);
    h.answer_placeholders_immediately();
    // Notices resolve their HTTP client from the runtime's cached context, as in production.
    h.cache_relay_transport();
    Runtime {
        h,
        _db: db.expect("a database under the harness lock"),
    }
}

/// A gated channel whose Claude pane is mid-turn on input typed over SSH.
struct Busy {
    pane: InjectPane,
    _gate: hook::OpenGate,
    rt: Runtime,
}

async fn busy() -> Busy {
    let rt = runtime().await;
    // The iMessage switch stays off: only the Discord gate opens this channel.
    let pane = InjectPane::new(CHANNEL_ID, "off");
    Busy {
        pane,
        _gate: hook::open_gate(CHANNEL_ID),
        rt,
    }
}

impl Runtime {
    /// Empties the channel's mailbox and disarms leftover save faults, so no task this scenario
    /// left writes its queue into the next harness's root, which reuses the channel.
    async fn finish(&self) {
        let channel = ChannelId::new(CHANNEL_ID);
        crate::services::turn_orchestrator::test_support::queue_save_faults(channel, true);
        let context = crate::services::discord::queue_persistence_context;
        let persistence = context(&self.h.shared, &ProviderKind::Claude, channel);
        self.h.shared.mailbox(channel).clear(persistence).await;
    }

    /// A background turn holds the mailbox, so input the pane does not take is queued.
    async fn hold_mailbox(&self) {
        claim_kinded(&self.h.shared, CHANNEL_ID, ActiveTurnKind::Background).await;
    }

    async fn queue(&self) -> Vec<String> {
        queue_texts(&self.h.shared, CHANNEL_ID).await
    }

    /// Reactions added to `message`.
    fn marks(&self, message: u64) -> Vec<String> {
        let ops = self.h.shared.turn_view_reconciler.ops().into_iter();
        let added = ops.filter(|op| op.add && op.target.message_id.get() == message);
        added.map(|op| op.emoji.to_string()).collect()
    }

    /// Bot posts other than turn placeholders.
    fn notices(&self) -> Vec<String> {
        let messages = self.h.messages().into_iter().map(|(_, text)| text);
        messages
            .filter(|text| !matches!(text.as_str(), "..." | "⠋ 계속 처리 중"))
            .collect()
    }

    fn starts(&self) -> usize {
        self.h.placeholder_posts() + self.h.provider_starts()
    }
}

/// The outcome the provider file holds for `message`, if any.
fn on_disk(message: u64) -> Option<String> {
    let path = disposition::test_support::ring_file(&ProviderKind::Claude);
    let raw = std::fs::read_to_string(path).ok()?;
    let ring: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let entries = ring["entries"].as_array()?.iter();
    let mut entries = entries.filter(|entry| entry["message_id"].as_u64() == Some(message));
    entries.next().map(|entry| entry["outcome"].to_string())
}

fn in_memory(message: u64) -> Option<InjectionOutcome> {
    let now = std::time::Instant::now();
    disposition::terminal(Some(&ProviderKind::Claude), MessageId::new(message), now)
}

/// A message an injection already took ends at the lookup however the channel stands: held
/// mid-turn, idle, or idle after a restart with only the provider file and no pane to resolve.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_redelivered_injected_message_ends_at_the_lookup_pg() {
    let rt = runtime().await;
    let _gate = hook::open_gate(CHANNEL_ID);
    let (channel, now_ms) = (
        ChannelId::new(CHANNEL_ID),
        chrono::Utc::now().timestamp_millis(),
    );
    let restarted = MessageId::new(fresh_id());
    let record = disposition::record_terminal;
    record(
        &ProviderKind::Claude,
        channel,
        restarted,
        InjectionOutcome::Observed,
        now_ms,
    )
    .unwrap();
    let mut observed = Vec::new();
    rt.h.deliver_user_message(restarted.get(), "status?")
        .await
        .unwrap();
    observed.push(("restarted", hook::seen(restarted.get()).offers, rt.starts()));
    let pane = InjectPane::new(CHANNEL_ID, "off");
    let now = std::time::Instant::now();
    for case in ["idle", "held"] {
        if case == "held" {
            rt.hold_mailbox().await;
        }
        let message = MessageId::new(fresh_id());
        let outcome = InjectionOutcome::Observed;
        disposition::note_terminal(&ProviderKind::Claude, channel, Some(message), outcome, now);
        rt.h.deliver_user_message(message.get(), "status?")
            .await
            .unwrap();
        observed.push((case, hook::seen(message.get()).offers, rt.starts()));
    }
    let left = (pane.keys(), rt.queue().await, rt.h.checkpoint());
    let none = [("restarted", 0, 0), ("idle", 0, 0), ("held", 0, 0)];
    rt.finish().await;
    assert_eq!((observed, left), (none.to_vec(), (vec![], vec![], None)));
}

/// Starts `message` and returns once its owner holds the reservation, parked at the first pane
/// capture until `go`.
async fn parked_at_capture(busy: &Busy, message: u64) -> tokio::task::JoinHandle<()> {
    busy.pane.set("hold", "");
    let task = busy.rt.h.spawn_user_message(message, "status?");
    let at_hold = busy.pane.path("at_hold");
    let parked = wait_until(WAIT, move || {
        let at_hold = at_hold.clone();
        Box::pin(async move { at_hold.exists() })
    });
    assert!(parked.await, "the owner reached its first pane capture");
    tokio::spawn(async move { task.await.unwrap().unwrap() })
}

/// An unclaimed handback lost during teardown remains recoverable without dispatch evidence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handed_back_message_without_scanner_retirement_is_recovered_pg() {
    let busy = busy().await;
    let rt = &busy.rt;
    rt.hold_mailbox().await;
    busy.pane.menu();
    let channel = ChannelId::new(CHANNEL_ID);
    let (earlier, answer) = (fresh_id(), fresh_id());
    let persistence = crate::services::discord::queue_persistence_context(
        &rt.h.shared,
        &ProviderKind::Claude,
        channel,
    );
    rt.h.shared.mailbox(channel).finish_turn(persistence).await;
    assert!(
        crate::services::discord::mailbox_try_start_turn(
            &rt.h.shared,
            channel,
            Arc::new(CancelToken::new()),
            serenity::UserId::new(USER_ID),
            MessageId::new(earlier)
        )
        .await
    );
    crate::services::discord::advance_last_message_checkpoint(
        &rt.h.shared,
        &ProviderKind::Claude,
        channel,
        MessageId::new(earlier),
    );
    let message = fresh_id();
    rt.h.deliver_user_message(message, "status?").await.unwrap();
    let handed = rt.queue().await;
    assert!(!disposition::dispatched::read(&ProviderKind::Claude, channel).contains(&message));
    crate::services::discord::mailbox_clear_channel(&rt.h.shared, &ProviderKind::Claude, channel)
        .await;
    rt.hold_mailbox().await;
    rt.h.seed_channel_history(&[
        (earlier, "earlier", false),
        (answer, "answer", true),
        (message, "status?", false),
    ]);
    rt.h.run_catch_up().await;
    let recovered = rt.queue().await;
    let settled = crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids(
        &ProviderKind::Claude,
        CHANNEL_ID,
    );
    assert!(!settled.contains(&message));
    rt.finish().await;
    assert_eq!(
        (handed, recovered),
        (vec!["status?".to_string()], vec!["status?".to_string()])
    );
}

/// A handback whose four writes all fail ends the message with the owner's resend notice: it is
/// neither queued behind input sent meanwhile nor marked, and the checkpoint stays before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handback_that_never_lands_ends_the_message_with_a_notice_pg() {
    let busy = busy().await;
    let rt = &busy.rt;
    rt.hold_mailbox().await;
    busy.pane.menu();
    let message = fresh_id();
    let request = parked_at_capture(&busy, message).await;
    send_meanwhile(&rt.h.shared, CHANNEL_ID, fresh_id(), "meanwhile").await;
    crate::services::turn_orchestrator::test_support::fail_queue_saves(
        ChannelId::new(CHANNEL_ID),
        5,
    );
    busy.pane.set("go", "");
    request.await.unwrap();
    let resend = "입력을 저장하지 못했습니다. 원본을 유지하고 다시 시도해 주세요.";
    let replies = rt.h.messages().into_iter();
    let replies = replies.filter(|(to, text)| *to == Some(message) && text == resend);
    let observed = (
        hook::seen(message).outcomes,
        rt.queue().await,
        rt.marks(message),
        rt.h.checkpoint(),
        replies.count(),
        rt.notices().len(),
    );
    let failed = vec!["HandbackFailed(\"handback_persistence\")".to_string()];
    let left = vec!["meanwhile".to_string()];
    rt.finish().await;
    assert_eq!(observed, (failed, left, vec![], None, 1, 1));
}

/// Whether intake recorded `message` as a consumed text command.
fn consumed(message: u64) -> bool {
    let root = crate::services::discord::runtime_store::last_message_root().expect("runtime root");
    let path = root
        .join("claude")
        .join(format!("{CHANNEL_ID}.consumed.json"));
    std::fs::read_to_string(path).is_ok_and(|raw| raw.contains(&message.to_string()))
}

/// The announce bot, which agent-to-agent sends post as.
const ANNOUNCE_ID: u64 = 940_487_400_000_011;
