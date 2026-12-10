//! Restart and the before-start policy receipt: which rows it takes, that it shows one stop and
//! clears the row, and that every row it cannot settle stays untouched and silent.
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE;
use crate::services::session_host;

const CHANNEL: u64 = 1_479_671_301_387_200_000;
const NONCE: &str = "nonce-before-start-restart";
const CURRENT: u64 = 9;

/// A change applied to a row's JSON.
type Edit = fn(&mut serde_json::Value);

/// A prior process's policy close on a saved row, under a fresh test root.
struct Fixture {
    _root: tempfile::TempDir,
    _env: crate::config::test_env::TestEnvVarGuard,
    _legacy: crate::services::tui_o::cutover::test_override::ChannelsGuard,
    provider: ProviderKind,
    row: inflight::InflightTurnState,
    shared: Arc<SharedData>,
}

impl Fixture {
    fn new(tag: &str, marked: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::set_agentdesk_root_for_test(root.path());
        let legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let provider = ProviderKind::Claude;
        let name = provider.build_tmux_session_name(&format!("before-start-{tag}"));
        if marked {
            let marker = session_host::session_temp_path(&name, "host_kind");
            std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
            std::fs::write(marker, "herdr").unwrap();
        }
        let mut row = inflight::InflightTurnState::new(
            provider.clone(),
            CHANNEL,
            None,
            1,
            2,
            3,
            "cold input".to_string(),
            None,
            Some(name),
            None,
            None,
            0,
        );
        row.turn_nonce = Some(NONCE.to_string());
        row.born_generation = 4;
        let row = edited(&row, |row| {
            row["herdr_before_start_stop"] = receipt("pending")
        });
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = CURRENT;
        Self {
            _root: root,
            _env: env,
            _legacy: legacy,
            provider,
            row,
            shared,
        }
    }

    /// Saves `row` and returns it as the loader reads it back.
    fn persist(&self, row: &inflight::InflightTurnState) -> inflight::InflightTurnState {
        std::fs::create_dir_all(self.path().parent().unwrap()).unwrap();
        std::fs::write(self.path(), serde_json::to_vec_pretty(row).unwrap()).unwrap();
        self.durable().unwrap()
    }

    fn path(&self) -> std::path::PathBuf {
        inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &self.provider,
            CHANNEL,
        )
    }

    fn bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(self.path()).ok()
    }

    fn durable(&self) -> Option<inflight::InflightTurnState> {
        inflight::load_inflight_state(&self.provider, CHANNEL)
    }

    async fn settle(
        &self,
        http: &Arc<serenity::Http>,
        row: &inflight::InflightTurnState,
    ) -> BeforeStartRestartReport {
        let decoded = decode(&self.shared, &self.provider, row).expect("a receipt row");
        decoded.settle(http, &self.shared, row).await
    }

    /// Runs the whole restart scan against a fresh fake Discord.
    async fn restore(&self) -> super::o_cut_recorder::DiscordRecorder {
        let discord = super::o_cut_recorder::start(CHANNEL).await;
        super::restore_inflight_turns(&discord.http, &self.shared, &self.provider).await;
        discord
    }
}

fn receipt(notice: &str) -> serde_json::Value {
    serde_json::json!({
        "protocol": 1,
        "kind": "unsubmitted_before_start_stop",
        "turn_nonce": NONCE,
        "admitted_generation": 5,
        "basis": "no_attempt",
        "notice": notice,
    })
}

fn edited(row: &inflight::InflightTurnState, edit: Edit) -> inflight::InflightTurnState {
    let mut value = serde_json::to_value(row).unwrap();
    edit(&mut value);
    serde_json::from_value(value).unwrap()
}

/// What the restart scan wrote to this channel.
fn written(discord: &super::o_cut_recorder::DiscordRecorder) -> Vec<String> {
    let path = format!("/channels/{CHANNEL}/messages");
    discord
        .calls()
        .into_iter()
        .filter(|call| {
            (call.route.starts_with("POST ") || call.route.starts_with("PATCH "))
                && call.route.contains(&path)
        })
        .map(|call| call.content.unwrap_or_default())
        .collect()
}

/// Where O owns the body a pending receipt's stop is one reply to the turn's message, never an
/// edit of it, and a delivered one only clears; an unreadable ownership keeps the row silent.
#[tokio::test(flavor = "current_thread")]
async fn an_o_owned_receipt_shows_its_stop_as_a_reply_then_clears() {
    use crate::services::tui_o::cutover::test_override::force_channels;
    let o_row: Edit =
        |row| row["runtime_kind"] = serde_json::to_value(RuntimeHandoffKind::ClaudeTui).unwrap();
    for (notice, sent) in [("pending", 1), ("delivered", 0)] {
        let fixture = Fixture::new("o-reply", false);
        let _o = force_channels(&[(CHANNEL, RuntimeHandoffKind::ClaudeTui)]);
        let mut row = edited(&fixture.row, o_row);
        if notice == "delivered" {
            row = edited(&row, |row| {
                row["herdr_before_start_stop"]["notice"] = "delivered".into()
            });
        }
        let row = fixture.persist(&row);
        let discord = super::o_cut_recorder::start(CHANNEL).await;
        let outcome = fixture.settle(&discord.http, &row).await;
        assert_eq!(outcome, BeforeStartRestartReport::Settled, "{notice}");
        assert!(fixture.durable().is_none(), "{notice}");
        let calls = discord.calls();
        assert_eq!(calls.len(), sent, "{notice}: {calls:?}");
        for call in calls {
            assert!(call.route.starts_with("POST "), "{call:?}");
            assert!(
                call.route
                    .ends_with(&format!("/channels/{CHANNEL}/messages"))
            );
            assert_eq!(call.content.as_deref(), Some(ADMITTED_ABORT_NOTICE));
            assert_eq!(
                call.reply_to.as_deref(),
                Some("3"),
                "a reply to the turn's message"
            );
        }
    }
    let fixture = Fixture::new("o-unreadable", false);
    let _o = force_channels(&[(CHANNEL, RuntimeHandoffKind::CodexTui)]);
    let row = fixture.persist(&edited(&fixture.row, o_row));
    let before = fixture.bytes();
    let discord = super::o_cut_recorder::start(CHANNEL).await;
    let outcome = fixture.settle(&discord.http, &row).await;
    assert_eq!(
        outcome,
        BeforeStartRestartReport::Retained("O ownership is unreadable")
    );
    assert_eq!(fixture.bytes(), before);
    assert!(discord.calls().is_empty(), "{:?}", discord.calls());
}

fn dead_http() -> Arc<serenity::Http> {
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(format!("http://{address}"))
            .ratelimiter_disabled(true)
            .build(),
    )
}

/// An unshown notice is never acked, so a later boot shows it; a durable ack is never shown again,
/// even when cleanup did not run after it.
#[tokio::test(flavor = "current_thread")]
async fn an_unshown_notice_waits_and_a_durable_ack_is_not_shown_again() {
    let fixture = Fixture::new("retry", false);
    let row = fixture.persist(&fixture.row);
    let before = fixture.bytes();
    let outcome = fixture.settle(&dead_http(), &row).await;
    assert!(matches!(outcome, BeforeStartRestartReport::Retained(_)));
    assert_eq!(fixture.bytes(), before, "no ack without a shown notice");

    let (shared, token) = (fixture.shared.clone(), Arc::new(CancelToken::new()));
    test_hooks::set_before_cleanup(Box::new(move || {
        Box::pin(async move {
            shared
                .mailbox(ChannelId::new(CHANNEL))
                .restore_active_turn(
                    token,
                    serenity::UserId::new(7),
                    serenity::MessageId::new(CHANNEL + 1),
                )
                .await;
        })
    }));
    let discord = super::o_cut_recorder::start(CHANNEL).await;
    let outcome = fixture.settle(&discord.http, &row).await;
    assert!(matches!(outcome, BeforeStartRestartReport::Retained(_)));
    assert_eq!(written(&discord), [ADMITTED_ABORT_NOTICE]);
    let acked = fixture.durable().expect("an actor arrived before cleanup");
    assert!(
        !acked
            .herdr_before_start_stop
            .as_ref()
            .unwrap()
            .notice_pending()
    );

    let mut next_boot = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut next_boot)
        .unwrap()
        .restart
        .current_generation = CURRENT + 1;
    let decoded = decode(&next_boot, &fixture.provider, &acked).unwrap();
    let discord = super::o_cut_recorder::start(CHANNEL).await;
    let outcome = decoded.settle(&discord.http, &next_boot, &acked).await;
    assert_eq!(outcome, BeforeStartRestartReport::Settled);
    assert!(discord.calls().is_empty(), "{:?}", discord.calls());
    assert!(fixture.durable().is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn s3act_b3b_all_receipt_precedes_replay_debt_pg() {
    let mut fixture = Fixture::new("b3b2-replay", false);
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    Arc::get_mut(&mut fixture.shared).unwrap().pg_pool = Some(pool.clone());
    fixture.row.full_response = "saved receipt debt".into();
    let id:i64=sqlx::query_scalar("INSERT INTO intake_outbox (target_instance_id,forwarded_by_instance_id,channel_id,user_msg_id,request_owner_id,user_text,turn_kind,agent_id,provider,status,replay_only,replay_disposition,replay_source_message_ids,replay_episode_nonce,replay_hold_reason,replay_preserved) VALUES ('worker','leader',$1,$2,'7',$3,'standard','agent','claude','unknown',TRUE,'withheld',$4,$5,'activity observed',$6) RETURNING id")
        .bind(CHANNEL.to_string()).bind(fixture.row.user_msg_id.to_string()).bind(&fixture.row.user_text)
        .bind(vec![fixture.row.user_msg_id.to_string()]).bind(&fixture.row.turn_nonce)
        .bind(serde_json::json!({"body":fixture.row.full_response})).fetch_one(&pool).await.unwrap();
    fixture.row.replay_receipt_id = Some(id);
    std::fs::create_dir_all(fixture.path().parent().unwrap()).unwrap();
    std::fs::write(
        fixture.path(),
        serde_json::to_vec_pretty(&fixture.row).unwrap(),
    )
    .unwrap();
    let before = fixture.bytes();
    HERDR_SETTLEMENT_OVERRIDE.set(false);
    let discord = fixture.restore().await;
    assert_eq!(
        fixture.bytes(),
        before,
        "classification before replay hydration/debt mutation"
    );
    assert!(
        discord.calls().is_empty(),
        "receipt debt must not reach Discord"
    );
    let canonical: (String, serde_json::Value) =
        sqlx::query_as("SELECT replay_disposition,replay_preserved FROM intake_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        canonical,
        (
            "withheld".into(),
            serde_json::json!({"body":"saved receipt debt"})
        )
    );
    assert!(
        super::mailbox_snapshot(&fixture.shared, ChannelId::new(CHANNEL))
            .await
            .cancel_token
            .is_none()
    );
    let mut ordinary = serde_json::to_value(&fixture.row).unwrap();
    ordinary
        .as_object_mut()
        .unwrap()
        .remove("herdr_before_start_stop");
    std::fs::write(
        fixture.path(),
        serde_json::to_vec_pretty(&ordinary).unwrap(),
    )
    .unwrap();
    let discord = fixture.restore().await;
    assert!(
        !discord.calls().is_empty(),
        "receipt-free replay debt really reaches Discord"
    );
    assert!(fixture.durable().unwrap().terminal_delivery_completed());
    pool.close().await;
}

/// A turn-mode turn has no anchor: a pending stop shows once as a reply to the user's message and
/// clears; a delivered one clears on its own notice id; one with no notice id is never cleared.
#[tokio::test(flavor = "current_thread")]
async fn a_turn_mode_anchorless_receipt_replies_to_the_user_message_then_clears() {
    use crate::services::tui_o::cutover::test_override::force_channels;
    // Its own nonce keeps the outbound dedupe from answering for another test's stop reply.
    let anchorless: Edit = |row| {
        row["runtime_kind"] = serde_json::to_value(RuntimeHandoffKind::ClaudeTui).unwrap();
        row["current_msg_id"] = 0.into();
        row["turn_nonce"] = "turn-mode-anchorless".into();
        row["herdr_before_start_stop"]["turn_nonce"] = "turn-mode-anchorless".into();
        row["anchorless_turn_mode"] = true.into();
    };
    let cases: [(&str, Edit, usize); 3] = [
        ("pending", |_| {}, 1),
        (
            "delivered",
            |row| {
                row["herdr_before_start_stop"]["notice"] = "delivered".into();
                row["stop_notice_message_id"] = 900_001.into();
            },
            0,
        ),
        (
            "delivered without a notice id",
            |row| {
                row["herdr_before_start_stop"]["notice"] = "delivered".into();
            },
            0,
        ),
    ];
    for (case, edit, sent) in cases {
        let fixture = Fixture::new("turn-mode", false);
        let _o = force_channels(&[(CHANNEL, RuntimeHandoffKind::ClaudeTui)]);
        let row = fixture.persist(&edited(&edited(&fixture.row, anchorless), edit));
        let before = fixture.bytes();
        let discord = super::o_cut_recorder::start(CHANNEL).await;
        let outcome = fixture.settle(&discord.http, &row).await;
        let calls = discord.calls();
        assert_eq!(calls.len(), sent, "{case}: {calls:?}");
        for call in &calls {
            assert!(call.route.starts_with("POST "), "{case}: {call:?}");
            assert_eq!(call.content.as_deref(), Some(ADMITTED_ABORT_NOTICE));
            assert_eq!(
                call.reply_to.as_deref(),
                Some("2"),
                "a reply to the user's message"
            );
        }
        if case == "delivered without a notice id" {
            assert!(
                matches!(outcome, BeforeStartRestartReport::Retained(_)),
                "{case}"
            );
            assert_eq!(fixture.bytes(), before, "{case}");
        } else {
            assert_eq!(outcome, BeforeStartRestartReport::Settled, "{case}");
            assert!(fixture.durable().is_none(), "{case}");
        }
    }
}
