use std::sync::Arc;

use crate::domain::ids::ChannelId;
use async_trait::async_trait;
use poise::serenity_prelude as serenity;
use tokio::sync::broadcast;
use tokio::time::{Duration, MissedTickBehavior};

use super::super::SharedData;
use super::super::turn_completion_events::TurnCompletionEvent;
use crate::domain::provider::ProviderKind;
use crate::services::tui_o::store::agy_delivery::TurnKey;

#[path = "typing/ownership.rs"]
mod ownership;
pub use ownership::start_launched_turn;

const TYPING_REFRESH_INTERVAL: Duration = Duration::from_secs(8);
const TYPING_MAX_LIFETIME: Duration = Duration::from_secs(6 * 60 * 60);

#[async_trait]
trait TypingTransport: Send + Sync {
    fn supervisor_owns_typing(&self, _channel: ChannelId) -> bool {
        false
    }

    async fn broadcast_typing(&self, channel_id: ChannelId) -> Result<(), String>;
}

struct SerenityTypingTransport {
    http: Arc<serenity::Http>,
    supervised_provider: Option<ProviderKind>,
}

#[async_trait]
impl TypingTransport for SerenityTypingTransport {
    fn supervisor_owns_typing(&self, channel: ChannelId) -> bool {
        self.supervised_provider
            .as_ref()
            .is_some_and(|provider| super::supervisor::observes(provider, channel.get()))
    }

    async fn broadcast_typing(&self, channel_id: ChannelId) -> Result<(), String> {
        crate::services::chat::outbound::rest::typing(&self.http, channel_id).await
    }
}

fn spawn_native_typing_indicator(
    shared: &Arc<SharedData>,
    http: Arc<serenity::Http>,
    channel_id: ChannelId,
    turn: (u64, Option<uuid::Uuid>),
    supervised_provider: Option<ProviderKind>,
) {
    let transport = SerenityTypingTransport {
        http,
        supervised_provider,
    };
    if transport.supervisor_owns_typing(channel_id) {
        return;
    }
    let finalize_rx =
        super::super::turn_completion_events::subscribe_turn_completion_events(shared);
    let recorded_rx = shared.recorded_prompt_ends.subscribe();
    spawn_typing_indicator_task(
        transport,
        channel_id,
        turn,
        TYPING_MAX_LIFETIME,
        finalize_rx,
        recorded_rx,
    );
}

fn spawn_typing_indicator_task<T>(
    transport: T,
    channel_id: ChannelId,
    turn: (u64, Option<uuid::Uuid>),
    max_lifetime: Duration,
    finalize_rx: broadcast::Receiver<TurnCompletionEvent>,
    recorded_rx: broadcast::Receiver<TurnKey>,
) -> tokio::task::JoinHandle<()>
where
    T: TypingTransport + 'static,
{
    super::super::task_supervisor::spawn_observed(
        "discord_native_typing_indicator",
        run_native_typing_indicator(
            transport,
            channel_id,
            turn,
            max_lifetime,
            finalize_rx,
            recorded_rx,
        ),
    )
}

pub(in crate::services::chat) async fn resume_recorded(
    http: Arc<serenity::Http>,
    channel_id: ChannelId,
) {
    let transport = SerenityTypingTransport {
        http,
        supervised_provider: None,
    };
    let _ = tokio::time::timeout(TYPING_MAX_LIFETIME, refresh_typing(&transport, channel_id)).await;
}

async fn refresh_typing(transport: &impl TypingTransport, channel_id: ChannelId) {
    let mut refresh = tokio::time::interval(TYPING_REFRESH_INTERVAL);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        refresh.tick().await;
        if transport.supervisor_owns_typing(channel_id) {
            break;
        }
        if let Err(error) = transport.broadcast_typing(channel_id).await {
            tracing::warn!(
                target: "agentdesk::services::discord::router::message_handler::typing_indicator",
                channel_id = channel_id.get(),
                error = %error,
                "Discord typing indicator broadcast failed; retrying refresh"
            );
            refresh.reset_after(super::supervisor::TYPING_RETRY);
        }
    }
}

async fn run_native_typing_indicator<T: TypingTransport>(
    transport: T,
    channel_id: ChannelId,
    (turn_id, nonce): (u64, Option<uuid::Uuid>),
    max_lifetime: Duration,
    mut finalize_rx: broadcast::Receiver<TurnCompletionEvent>,
    mut recorded_rx: broadcast::Receiver<TurnKey>,
) {
    let lifetime = tokio::time::sleep(max_lifetime);
    tokio::pin!(lifetime);

    let sending = refresh_typing(&transport, channel_id);
    tokio::pin!(sending);
    loop {
        tokio::select! {
            biased;
            _ = &mut lifetime => break,
            event = finalize_rx.recv() => match event {
                Ok(event)
                    if event.channel_id == channel_id && event.turn_id == Some(turn_id) => break,
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)
                    | broadcast::error::RecvError::Closed) => break,
            },
            event = recorded_rx.recv() => match event {
                Ok(key)
                    if key.destination.get() == channel_id.get() && key.id.get() == turn_id && Some(key.nonce) == nonce => {
                    tracing::info!(channel_id = channel_id.get(), turn_id, activity = "Idle", "recorded ACP typing stopped");
                    break;
                }
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)
                    | broadcast::error::RecvError::Closed) => break,
            },
            () = &mut sending => break,
        }
    }
}

#[cfg(test)]
#[path = "typing/tests"]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    #[derive(Default)]
    struct CountingTransport {
        calls: Arc<AtomicUsize>,
        fail: Arc<AtomicBool>,
        supervised: Arc<AtomicBool>,
    }

    #[async_trait]
    impl TypingTransport for CountingTransport {
        fn supervisor_owns_typing(&self, _channel: ChannelId) -> bool {
            self.supervised.load(Ordering::SeqCst)
        }

        async fn broadcast_typing(&self, _channel_id: ChannelId) -> Result<(), String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                Err("typing denied".to_owned())
            } else {
                Ok(())
            }
        }
    }

    async fn yield_until(predicate: impl Fn() -> bool) {
        for _ in 0..16 {
            if predicate() {
                return;
            }
            tokio::task::yield_now().await;
        }
    }

    fn test_receivers() -> (
        broadcast::Sender<TurnCompletionEvent>,
        broadcast::Receiver<TurnCompletionEvent>,
        broadcast::Sender<TurnKey>,
        broadcast::Receiver<TurnKey>,
    ) {
        let (finalize_tx, finalize_rx) = broadcast::channel(8);
        let (recorded_tx, recorded_rx) = broadcast::channel(8);
        (finalize_tx, finalize_rx, recorded_tx, recorded_rx)
    }

    #[tokio::test(start_paused = true)]
    async fn typing_retriggers_every_eight_seconds_until_finalize() {
        let channel_id = ChannelId::new(4571);
        let turn_id = 11;
        let calls = Arc::new(AtomicUsize::new(0));
        let fail = Arc::new(AtomicBool::new(true));
        let (finalize_tx, finalize_rx, _recorded_tx, recorded_rx) = test_receivers();
        let task = spawn_typing_indicator_task(
            CountingTransport {
                calls: calls.clone(),
                fail: fail.clone(),
                ..Default::default()
            },
            channel_id,
            (turn_id, None),
            TYPING_MAX_LIFETIME,
            finalize_rx,
            recorded_rx,
        );

        yield_until(|| calls.load(Ordering::SeqCst) == 1).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        assert!(!task.is_finished());
        tokio::time::advance(Duration::from_secs(29)).await;
        tokio::task::yield_now().await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        fail.store(false, Ordering::SeqCst);
        tokio::time::advance(Duration::from_secs(1)).await;
        yield_until(|| calls.load(Ordering::SeqCst) == 2).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        tokio::time::advance(Duration::from_secs(7)).await;
        tokio::task::yield_now().await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        tokio::time::advance(Duration::from_secs(1)).await;
        yield_until(|| calls.load(Ordering::SeqCst) == 3).await;
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        fail.store(true, Ordering::SeqCst);
        tokio::time::advance(Duration::from_secs(8)).await;
        yield_until(|| calls.load(Ordering::SeqCst) == 4).await;
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        tokio::time::advance(Duration::from_secs(29)).await;
        tokio::task::yield_now().await;
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        tokio::time::advance(Duration::from_secs(1)).await;
        yield_until(|| calls.load(Ordering::SeqCst) == 5).await;
        assert_eq!(calls.load(Ordering::SeqCst), 5);
        assert!(!task.is_finished());

        fail.store(false, Ordering::SeqCst);
        tokio::time::advance(Duration::from_secs(29)).await;
        tokio::task::yield_now().await;
        assert_eq!(calls.load(Ordering::SeqCst), 5);
        tokio::time::advance(Duration::from_secs(1)).await;
        yield_until(|| calls.load(Ordering::SeqCst) == 6).await;
        assert_eq!(calls.load(Ordering::SeqCst), 6);
        tokio::time::advance(Duration::from_secs(8)).await;
        yield_until(|| calls.load(Ordering::SeqCst) == 7).await;
        assert_eq!(calls.load(Ordering::SeqCst), 7);

        fail.store(true, Ordering::SeqCst);
        tokio::time::advance(Duration::from_secs(8)).await;
        yield_until(|| calls.load(Ordering::SeqCst) == 8).await;
        assert_eq!(calls.load(Ordering::SeqCst), 8);
        assert!(!task.is_finished());

        finalize_tx
            .send(TurnCompletionEvent::for_turn(channel_id, turn_id))
            .expect("typing loop must subscribe to finalize events");
        yield_until(|| task.is_finished()).await;
        assert!(task.is_finished());

        tokio::time::advance(Duration::from_secs(30)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 8);

        for takeover in [false, true] {
            let calls = Arc::new(AtomicUsize::new(0));
            let supervised = Arc::new(AtomicBool::new(false));
            let nonce = uuid::Uuid::new_v4();
            let (_finalize_tx, finalize_rx, recorded_tx, recorded_rx) = test_receivers();
            let task = spawn_typing_indicator_task(
                CountingTransport {
                    calls: calls.clone(),
                    fail: Arc::new(AtomicBool::new(true)),
                    supervised: supervised.clone(),
                },
                channel_id,
                (turn_id, Some(nonce)),
                TYPING_MAX_LIFETIME,
                finalize_rx,
                recorded_rx,
            );
            yield_until(|| calls.load(Ordering::SeqCst) == 1).await;
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert!(!task.is_finished());
            if takeover {
                supervised.store(true, Ordering::SeqCst);
                tokio::time::advance(Duration::from_secs(29)).await;
                assert_eq!(calls.load(Ordering::SeqCst), 1);
                assert!(!task.is_finished());
                tokio::time::advance(Duration::from_secs(1)).await;
            } else {
                recorded_tx
                    .send(TurnKey {
                        destination: channel_id.get().try_into().unwrap(),
                        id: turn_id.try_into().unwrap(),
                        nonce,
                    })
                    .unwrap();
            }
            yield_until(|| task.is_finished()).await;
            assert!(task.is_finished());
            tokio::time::advance(Duration::from_secs(30)).await;
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn previous_turn_completion_does_not_stop_next_turn_typing() {
        for (channel, turn, signal_channel, signal_turn) in
            [(4575, 22, 4575, 21), (4573, 14, 4574, 14)]
        {
            let calls = Arc::new(AtomicUsize::new(0));
            let (finalize_tx, finalize_rx, _recorded_tx, recorded_rx) = test_receivers();
            let task = spawn_typing_indicator_task(
                CountingTransport {
                    calls: calls.clone(),
                    ..Default::default()
                },
                ChannelId::new(channel),
                (turn, None),
                TYPING_MAX_LIFETIME,
                finalize_rx,
                recorded_rx,
            );

            yield_until(|| calls.load(Ordering::SeqCst) == 1).await;
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            finalize_tx
                .send(TurnCompletionEvent::for_turn(
                    ChannelId::new(signal_channel),
                    signal_turn,
                ))
                .unwrap();
            tokio::time::advance(Duration::from_secs(8)).await;
            yield_until(|| calls.load(Ordering::SeqCst) == 2).await;
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            assert!(!task.is_finished());
            task.abort();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn recorded_terminal_stops_only_its_typing_even_with_a_pending_send() {
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use tokio::sync::{mpsc, oneshot};
        use uuid::Uuid;

        struct Gated(mpsc::UnboundedSender<oneshot::Sender<()>>, Arc<AtomicUsize>);

        #[async_trait]
        impl TypingTransport for Gated {
            async fn broadcast_typing(&self, _: ChannelId) -> Result<(), String> {
                let (permit, granted) = oneshot::channel();
                self.0.send(permit).unwrap();
                granted.await.unwrap();
                self.1.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }

        let channel_id = ChannelId::new(9629);
        let id = 41;
        let nonce = Uuid::new_v4();
        let calls = Arc::new(AtomicUsize::new(0));
        let (pending, mut sends) = mpsc::unbounded_channel();
        let (_finalize_tx, finalize_rx, recorded_tx, recorded_rx) = test_receivers();
        let task = spawn_typing_indicator_task(
            Gated(pending, calls.clone()),
            channel_id,
            (id, Some(nonce)),
            TYPING_MAX_LIFETIME,
            finalize_rx,
            recorded_rx,
        );

        let first = await_within(sends.recv(), WAIT_CAP).await.unwrap();
        let ended = |channel_id: u64, turn_id: u64, nonce| {
            recorded_tx
                .send(TurnKey {
                    destination: channel_id.try_into().unwrap(),
                    id: turn_id.try_into().unwrap(),
                    nonce,
                })
                .unwrap();
        };
        ended(channel_id.get(), id, Uuid::new_v4());
        ended(channel_id.get(), id + 1, nonce);
        ended(channel_id.get() + 1, id, nonce);
        first.send(()).unwrap();
        yield_until(|| calls.load(Ordering::SeqCst) == 1).await;
        tokio::time::advance(TYPING_REFRESH_INTERVAL).await;
        let delayed = await_within(sends.recv(), WAIT_CAP).await.unwrap();
        ended(channel_id.get(), id, nonce);
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .unwrap()
            .unwrap();
        assert!(delayed.send(()).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn max_lifetime_stops_typing_without_terminal_signal() {
        let channel_id = ChannelId::new(4576);
        let calls = Arc::new(AtomicUsize::new(0));
        let (_finalize_tx, finalize_rx, _recorded_tx, recorded_rx) = test_receivers();
        let max_lifetime = Duration::from_secs(17);
        let task = spawn_typing_indicator_task(
            CountingTransport {
                calls: calls.clone(),
                ..Default::default()
            },
            channel_id,
            (31, None),
            max_lifetime,
            finalize_rx,
            recorded_rx,
        );

        yield_until(|| calls.load(Ordering::SeqCst) >= 1).await;
        assert!(calls.load(Ordering::SeqCst) >= 1);

        tokio::time::advance(max_lifetime).await;
        yield_until(|| task.is_finished()).await;
        assert!(task.is_finished());

        let calls_at_expiry = calls.load(Ordering::SeqCst);
        tokio::time::advance(Duration::from_secs(16)).await;
        assert_eq!(calls.load(Ordering::SeqCst), calls_at_expiry);
    }
}
