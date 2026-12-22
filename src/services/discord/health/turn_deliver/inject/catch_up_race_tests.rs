use super::*;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use crate::services::discord::health::{
    HealthRegistry, InjectPane, claim_kinded, register_inject_runtime,
};
use crate::services::discord::router;
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::turn_orchestrator::{InterventionMode, SourceMessageQueuedGeneration};
use poise::serenity_prelude::{self as serenity, UserId};

const TEXT: &str = "status?\nline two\nline three";

#[test]
fn turn_deliver_inject_settings_share_cached_policy() {
    static GATES: AtomicUsize = AtomicUsize::new(0);
    let allowed = |provider, channel| {
        Origin::queued_head_gate_enabled(provider, channel, None, |_, _| {
            GATES.fetch_add(1, Ordering::SeqCst);
            true
        })
    };
    let primary = ChannelId::new(910_601);
    let other = ChannelId::new(910_602);
    let unknown = ChannelId::new(910_603);
    let claude = &ProviderKind::Claude;
    assert!(!allowed(claude, unknown));
    assert_eq!(
        settings::channel(unknown.get()).program(),
        PathBuf::from("agentdesk-no-tmux")
    );

    for (value, enabled, expected) in [
        (" external ", true, (true, 1, 1, 1)),
        ("External", true, (false, 1, 0, 0)),
        ("all", false, (false, 1, 1, 0)),
    ] {
        let mode_reads = Arc::new(AtomicUsize::new(0));
        let head_reads = Arc::new(AtomicUsize::new(0));
        let changed = Arc::new(AtomicBool::new(false));
        let readers = Arc::new(settings::Readers::new(
            {
                let reads = mode_reads.clone();
                let changed = changed.clone();
                move || {
                    reads.fetch_add(1, Ordering::SeqCst);
                    Some(
                        if changed.load(Ordering::SeqCst) {
                            "off"
                        } else {
                            value
                        }
                        .to_owned(),
                    )
                }
            },
            {
                let reads = head_reads.clone();
                let changed = changed.clone();
                move || {
                    reads.fetch_add(1, Ordering::SeqCst);
                    enabled != changed.load(Ordering::SeqCst)
                }
            },
        ));
        test_hook::set_readers(primary.get(), readers.clone());
        test_hook::set_readers(other.get(), readers);
        test_hook::set(other.get(), InjectMode::Off, "agentdesk-no-tmux".into());
        assert!(!allowed(claude, other));
        assert!(!allowed(&ProviderKind::Codex, primary));
        assert_eq!(mode_reads.load(Ordering::SeqCst), 0);
        assert_eq!(head_reads.load(Ordering::SeqCst), 0);
        let observe = || {
            (
                allowed(claude, primary),
                mode_reads.load(Ordering::SeqCst),
                head_reads.load(Ordering::SeqCst),
                GATES.swap(0, Ordering::SeqCst),
            )
        };
        let first = observe();
        changed.store(true, Ordering::SeqCst);
        assert_eq!(mode(primary.get()), InjectMode::parse(Some(value)));
        test_hook::clear(other.get());
        assert!(!allowed(claude, other));
        let again = observe();
        test_hook::clear(primary.get());
        assert!(!allowed(claude, primary));
        assert_eq!(first, expected, "{value}");
        assert_eq!(again, expected, "{value}");
    }
}

#[derive(Clone, Default)]
struct RestState {
    markers: Arc<Mutex<HashSet<String>>>,
    notices: Arc<AtomicUsize>,
    injected_puts: Arc<AtomicUsize>,
}

async fn rest(State(state): State<RestState>, request: Request<Body>) -> Response {
    let path = request.uri().path().to_string();
    let method = request.method();
    if let Some((_, marker)) = path.split_once("/reactions/") {
        let marker = marker.trim_end_matches("/@me").to_string();
        if method == Method::PUT {
            if marker == "➕" || marker.eq_ignore_ascii_case("%E2%9E%95") {
                state.injected_puts.fetch_add(1, Ordering::SeqCst);
            }
            state.markers.lock().unwrap().insert(marker);
        } else if method == Method::DELETE {
            state.markers.lock().unwrap().remove(&marker);
        }
        return StatusCode::NO_CONTENT.into_response();
    }
    let user = json!({"id": "200", "username": "writer", "discriminator": "0"});
    if path == "/api/v10/guilds/1/members/200" {
        return axum::Json(
            json!({"user": user, "nick": "writer", "roles": [], "deaf": false,
            "mute": false, "flags": 0}),
        )
        .into_response();
    }
    if let Some(tail) = path.strip_prefix("/api/v10/channels/") {
        if let Some((channel, message)) = tail.split_once("/messages/") {
            return axum::Json(json!({"id": message, "channel_id": channel, "author": user,
                "content": "status?", "timestamp": "2026-10-20T11:00:00Z", "edited_timestamp": null,
                "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
                "attachments": [], "embeds": [], "pinned": false, "type": 0}))
            .into_response();
        }
        if tail.ends_with("/messages") {
            if method == Method::POST {
                state.notices.fetch_add(1, Ordering::SeqCst);
                return axum::Json(json!({"id": "940720200000999", "channel_id": tail.trim_end_matches("/messages"),
                    "author": user, "content": "queue notice", "timestamp": "2026-10-20T11:00:00Z",
                    "edited_timestamp": null, "tts": false, "mention_everyone": false,
                    "mentions": [], "mention_roles": [], "attachments": [], "embeds": [],
                    "pinned": false, "type": 0})).into_response();
            }
            return axum::Json(json!([])).into_response();
        }
        return axum::Json(json!({"id": tail, "type": 0, "guild_id": "1",
            "name": format!("inject-{tail}"), "position": 0, "permission_overwrites": [],
            "nsfw": false, "parent_id": null}))
        .into_response();
    }
    (
        StatusCode::NOT_FOUND,
        axum::Json(json!({"message": "unexpected test endpoint", "code": 0})),
    )
        .into_response()
}

struct Transport {
    ctx: serenity::Context,
    state: RestState,
    _rest: crate::services::discord::shared_state::test_rest::Guard,
    http: tokio::task::JoinHandle<()>,
    gateway: tokio::task::JoinHandle<()>,
}

impl Transport {
    async fn new() -> Self {
        let (_, gateway_url, gateway) =
            discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let state = RestState::default();
        let app = axum::Router::new().fallback(rest).with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let ctx = discord_mock::serenity_context(proxy, gateway_url).await;
        let _rest = crate::services::discord::shared_state::test_rest::install(ctx.http.clone());
        Self {
            ctx,
            state,
            _rest,
            http,
            gateway,
        }
    }

    fn pending_present(&self) -> bool {
        self.state
            .markers
            .lock()
            .unwrap()
            .iter()
            .any(|marker| marker.eq_ignore_ascii_case("%F0%9F%93%AC") || marker == "📬")
    }

    fn notice_count(&self) -> usize {
        self.state.notices.load(Ordering::SeqCst)
    }

    fn injected_put_count(&self) -> usize {
        self.state.injected_puts.load(Ordering::SeqCst)
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.http.abort();
        self.gateway.abort();
    }
}

fn queued(message: MessageId, generation: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(200),
        author_is_bot: false,
        message_id: message,
        queued_generation: generation,
        source_message_ids: vec![message],
        source_message_queued_generations: vec![SourceMessageQueuedGeneration::user_instruction(
            message, generation,
        )],
        source_text_segments: Vec::new(),
        text: TEXT.into(),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn catch_up_mended_head_clears_pending_marker_without_another_paste_pg() {
    use crate::services::turn_orchestrator::{HeadOutcome, HeadSettle, QueuedHeadClaim};
    use std::io::Write;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = ChannelId::new(940_720_200_000_300);
    let message = MessageId::new(channel.get() + 100);
    let generation = crate::services::discord::runtime_store::process_generation();
    let shared =
        register_inject_runtime(&HealthRegistry::new(), &[channel.get()], Some(pool)).await;
    claim_kinded(&shared, channel.get(), ActiveTurnKind::Background).await;
    let pane = InjectPane::new(channel.get(), "all");
    test_hook::set_queued_head(channel.get(), true);
    let transport = Transport::new().await;
    shared
        .http
        .cached_serenity_ctx
        .set(transport.ctx.clone())
        .unwrap();
    shared.turn_view_reconciler.enable_test_http_reactions();
    let head = queued(message, generation);
    let identity = QueueIdentity::of(&head);
    let enqueue = crate::services::discord::queue_io::with_post_enqueue_idle_queue_kick_suppressed(
        crate::services::discord::mailbox_enqueue_intervention(
            &shared,
            &ProviderKind::Claude,
            channel,
            head,
        ),
    )
    .await;
    assert!(enqueue.enqueued && enqueue.persistence_error.is_none());
    let persistence = crate::services::discord::queue_persistence_context(
        &shared,
        &ProviderKind::Claude,
        channel,
    );
    let mailbox = shared.mailbox(channel);
    let QueuedHeadClaim::Reserved(mut ticket) = mailbox
        .claim_queued_head(identity, persistence.clone())
        .await
    else {
        panic!("fixture reserves the queued head");
    };
    let nonce = "7202abcd";
    let path = pane.path(InjectPane::TRANSCRIPT);
    ticket
        .name_paste(nonce, &path, Some(InjectPane::SESSION.into()))
        .unwrap();
    let HeadSettle::Committed(Some(ticket)) = mailbox
        .settle_queued_head(ticket, HeadOutcome::MayHaveSent, persistence.clone())
        .await
    else {
        panic!("fixture records the paste attempt");
    };
    assert!(matches!(
        mailbox
            .settle_queued_head(ticket, HeadOutcome::Unconfirmed, persistence)
            .await,
        HeadSettle::Unknown
    ));
    crate::services::discord::queue_marker::note_added_queued_generation(
        &shared,
        &transport.ctx.http,
        channel,
        message,
        '📬',
        generation,
        "catch_up_fixture",
    )
    .await;
    assert!(transport.pending_present());
    let frame =
        crate::services::tui_input::human_frame::plain_inject("", "200", "ann", nonce, TEXT);
    let who = ("claude", InjectPane::SESSION, nonce, "200");
    crate::services::tui_input::human_frame::history::register(who, &path, 0, &frame).unwrap();
    let stamp = chrono::Utc::now().to_rfc3339();
    let mut transcript = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for record in [
        json!({"type": "queue-operation", "operation": "enqueue", "timestamp": stamp,
            "sessionId": InjectPane::SESSION, "content": frame}),
        json!({"type": "queue-operation", "operation": "remove", "timestamp": stamp,
            "sessionId": InjectPane::SESSION, "content": frame, "reason": "absorbed_mid_turn",
            "commandUuid": "catch-up-command", "deliveryId": "catch-up-delivery"}),
        json!({"type": "attachment", "timestamp": stamp, "sessionId": InjectPane::SESSION,
            "attachment": {"type": "queued_command", "prompt": frame, "source_uuid": "catch-up-command",
                "delivery_id": "catch-up-delivery", "commandMode": "prompt", "origin": {"kind": "human"}, "humanTurn": true}}),
    ] {
        writeln!(transcript, "{record}").unwrap();
    }
    let request = HumanInputRequest {
        channel_id: channel,
        provider: ProviderKind::Claude,
        text: TEXT.into(),
        author_id: 200,
        source: "queued".into(),
        metadata: None,
        channel_name_hint: None,
    };
    assert_eq!(
        transport.injected_put_count(),
        0,
        "Unknown is not yet confirmed"
    );
    let mended = super::queued_reconcile::mend(&shared, &request, None, |_, _| true).await;
    assert!(matches!(
        mended,
        Some(InjectAttempt::NotSent(super::queued_support::RECONCILED))
    ));
    assert!(
        crate::services::discord::mailbox_snapshot(&shared, channel)
            .await
            .intervention_queue
            .is_empty()
    );
    assert!(
        pane.keys().is_empty(),
        "transcript proof must never type the input again"
    );
    assert!(
        !transport.pending_present(),
        "mend confirmation also clears the existing pending marker"
    );
    assert_eq!(
        transport.injected_put_count(),
        1,
        "mend confirmation must PUT the injected marker exactly once"
    );
    crate::services::discord::queue_marker::note_added_queued_generation(
        &shared,
        &transport.ctx.http,
        channel,
        message,
        '📬',
        generation,
        "intake_gate_queue_pending",
    )
    .await;
    assert!(
        !transport.pending_present(),
        "mended input rejects a late pending marker too"
    );
}
