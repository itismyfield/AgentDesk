use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::inflight;
use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion::record;
use crate::services::discord::{
    receipt_settle,
    turn_finalizer::native_effects::{NativeEffectPorts, capture_evidence},
};
use crate::services::tui_input::human_frame::history::v2::native::{Outcome, Settlement};
use crate::services::tui_o::writer::input_facts::native::Evidence;
use serde_json::json;
use sqlx::PgPool;
use std::path::{Path, PathBuf};

const NS: &str = "native-fixture";

#[path = "native_completion_work_tests.rs"]
mod work_dispatch;

struct CompletionFixture {
    _runtime: TestRuntimeRootGuard,
    db: TestPostgresDb,
    pool: PgPool,
    root: PathBuf,
    singleton: crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
}

impl CompletionFixture {
    async fn new() -> Self {
        let runtime = TestRuntimeRootGuard::new();
        Self::in_runtime(runtime).await
    }

    async fn in_runtime(runtime: TestRuntimeRootGuard) -> Self {
        let root = runtime.path().canonicalize().unwrap();
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let root = root.join("runtime");
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        Self {
            _runtime: runtime,
            db,
            pool,
            root,
            singleton,
        }
    }

    fn input(&self, channel: u64) -> Fixture {
        Fixture::at(self.root.join("injected_frames.json"), channel, true)
    }

    fn shared(&self, generation: u64) -> Arc<SharedData> {
        super::native_redesign_red::r3_boot(
            self.root.parent().unwrap(),
            &self.singleton,
            &self.pool,
            generation,
        )
    }

    async fn primary(
        &self,
        shared: &Arc<SharedData>,
        channel: u64,
    ) -> (
        Fixture,
        crate::services::turn_orchestrator::native_settlement::AttemptId,
        super::terminal::EffectOwner,
        inflight::InflightTurnState,
    ) {
        let target = json!({"host":"herdr","owner":"fixture-pane","root":self.root,"execution_nonce":"incarnation-1"});
        let (fixture, id, owner) = super::terminal::effect_fixture(
            shared,
            &self.root.join(format!("completion-{channel}.json")),
            channel,
            true,
            target,
        )
        .await;
        b2b_active(&fixture, shared).await;
        let row = b2b_row(&fixture);
        (fixture, id, owner, row)
    }

    async fn commit(
        &self,
        owner: &super::terminal::EffectOwner,
        id: &crate::services::turn_orchestrator::native_settlement::AttemptId,
        input: &Fixture,
        row: &inflight::InflightTurnState,
        body: Option<&str>,
    ) {
        let evidence = proof_in(input, &id.namespace, body, Disposition::Executed);
        super::terminal::exact_member(
            owner,
            id,
            input,
            evidence.membership_range.unwrap().1,
            evidence.range.1,
        )
        .await;
        let revision = crate::db::session_transcripts::capture_native_transcript_revision(
            &self.pool,
            &turn(row),
            &row.channel_id.to_string(),
        )
        .await
        .unwrap();
        let mut store = owner.lock().await;
        let (command, payload) = capture_evidence(
            store.settlement().attempt(id).unwrap(),
            id,
            &evidence,
            Some(row),
            None,
            Some(revision),
            true,
        )
        .unwrap();
        store
            .publish_effect(id.clone(), command, payload)
            .await
            .unwrap();
    }

    async fn close(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

fn on_disk(channel: u64) -> Option<inflight::InflightTurnState> {
    inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel)
}

fn proof(f: &Fixture, body: Option<&str>, disposition: Disposition) -> Evidence {
    proof_in(f, NS, body, disposition)
}

pub(super) fn proof_in(
    f: &Fixture,
    namespace: &str,
    body: Option<&str>,
    disposition: Disposition,
) -> Evidence {
    let assistant = |id: &str, text: &str| {
        format!(
            "{}\n",
            json!({"type":"assistant","uuid":id,"sessionId":"native",
            "message":{"id":id,"role":"assistant","content":[{"type":"text","text":text}]}})
        )
    };
    let opening = format!(
        "{}\n",
        json!({"type":"user","uuid":"own","sessionId":"native",
        "message":{"content":"한국어 원본 입력"}})
    );
    let opening_end = opening.len() as u64;
    let earlier = body.map_or(String::new(), |_| assistant("earlier", "earlier answer"));
    let start = opening_end + earlier.len() as u64;
    let mut text = opening + &earlier;
    if let Some(body) = body {
        text += &assistant("answer", body);
        text += &format!(
            "{}\n",
            json!({"type":"user","uuid":"follower","sessionId":"native",
            "message":{"content":"follower prompt"}})
        );
        text += &assistant("continuation", "continued answer");
    }
    let closer_start = text.len() as u64;
    text += &format!(
        "{}\n",
        json!({"type":"system","subtype":"turn_duration","sessionId":"native"})
    );
    let end = text.len() as u64;
    std::fs::write(&f.ticket.source.as_ref().unwrap().transcript, text).unwrap();
    Evidence::completed_for_test(
        namespace.into(),
        f.ticket.clone(),
        start,
        (opening_end, closer_start, end),
        "own".into(),
        disposition,
    )
}

fn durable(f: &Fixture, evidence: &Evidence) -> Settlement {
    f.history.note_native_any_key(NS, &f.ticket).unwrap();
    let outcome = Outcome {
        disposition: evidence.disposition.clone(),
        range: Some([evidence.range.0, evidence.range.1]),
        extra: serde_json::Map::from_iter([("native_proof".into(), json!(evidence))]),
    };
    assert!(
        f.history
            .record_native_outcome(NS, &f.ticket, &outcome)
            .unwrap()
    );
    f.history.try_native_settlement(NS, &f.ticket).unwrap()
}

fn turn(row: &inflight::InflightTurnState) -> String {
    format!("discord:{}:{}", row.channel_id, row.user_msg_id)
}

async fn transcript(pool: &PgPool, turn_id: &str) -> Option<(String, bool)> {
    sqlx::query_as(
        "SELECT assistant_message, channel_context FROM session_transcripts WHERE turn_id = $1",
    )
    .bind(turn_id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

#[test]
fn native_8148_completion_records_only_its_own_run_once_pg() {
    if work_dispatch::queued_t2_clear_child() {
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(completion_records_only_its_own_run_once());
    work_dispatch::queued_t2_clear_children(concat!(
        module_path!(),
        "::native_8148_completion_records_only_its_own_run_once_pg"
    ));
}

async fn completion_records_only_its_own_run_once() {
    use crate::db::session_transcripts::{
        RecentContextBoundary, RecentContextBoundaryKind, fetch_recent_channel_prompt_context,
        record_recent_context_boundary,
    };

    let fixture = CompletionFixture::new().await;
    let pool = &fixture.pool;
    let shared = fixture.shared(1);
    let boundary = RecentContextBoundary {
        kind: RecentContextBoundaryKind::Cleared,
        previous_session: None,
    };
    for (index, (case, context)) in [
        ("shared", Some(true)),
        ("routine", Some(false)),
        ("covered", Some(true)),
        ("clear-fence", Some(false)),
        ("cancelled", None),
        ("replaced", None),
        ("cleared", None),
        ("unreadable", None),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = ChannelId::new(81480500 + index as u64);
        let f = Fixture::at(
            fixture.root.join(format!("{case}.json")),
            channel.get(),
            true,
        );
        let mut row = b2b_row(&f);
        if case == "routine" {
            row.routine_presentation = row.routine_presentation.clone().isolate_run();
        }
        let key = TurnKey::new(channel, row.user_msg_id, row.born_generation)
            .with_episode_nonce(row.turn_nonce.as_deref());
        let channel = channel.to_string();
        let clear = || record_recent_context_boundary(Some(pool), &channel, &boundary);
        let turn_id = turn(&row);
        inflight::save_inflight_state(&row).unwrap();
        let disposition = if case == "cancelled" {
            Disposition::Cancelled
        } else {
            Disposition::Executed
        };
        let evidence = proof(&f, Some("own answer"), disposition);
        let settlement = durable(&f, &evidence);
        if case == "routine" {
            sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('native-completion', 'fixture', 'fixture')").execute(pool).await.unwrap();
            sqlx::query("INSERT INTO routine_runs (id, routine_id, turn_id, result_json) VALUES ('run', 'native-completion', $1, $2)")
                .bind(&turn_id).bind(json!({"channel_id":channel})).execute(pool).await.unwrap();
        }
        match case {
            "replaced" => {
                let mut successor = row.clone();
                successor.turn_start_offset = Some(1);
                inflight::save_inflight_state(&successor).unwrap();
            }
            "cleared" => assert!(inflight::clear_inflight_state(
                &ProviderKind::Claude,
                row.channel_id
            )),
            "clear-fence" => clear().await.unwrap(),
            "unreadable" => {
                std::fs::write(&f.ticket.source.as_ref().unwrap().transcript, "").unwrap()
            }
            _ => {}
        }
        let replay = || record(&shared, &settlement, &evidence, key, Some(&row), None);
        let rows = || {
            sqlx::query_as::<_, (i64, String, bool)>(
                "SELECT id, assistant_message, channel_context FROM session_transcripts WHERE turn_id = $1",
            )
            .bind(&turn_id)
            .fetch_all(pool)
        };
        replay().await;
        let saved = rows().await.unwrap();
        assert_eq!(saved.len(), usize::from(context.is_some()), "{case}");
        if let Some(expected) = context {
            let (_, body, channel_context) = &saved[0];
            assert!(
                body.contains("own answer") && body.contains("continued answer"),
                "{case}: {body}"
            );
            assert!(!body.contains("earlier answer"), "{case}: {body}");
            assert_eq!(*channel_context, expected, "{case}");
        }
        let clears: &[bool] = match case {
            "covered" => &[true, false],
            "clear-fence" => &[false, true],
            _ => &[false],
        };
        for &clear_before_replay in clears {
            if clear_before_replay {
                clear().await.unwrap();
            }
            replay().await;
            assert_eq!(rows().await.unwrap(), saved, "{case}");
            if matches!(case, "covered" | "clear-fence") {
                let (pairs, pending) = fetch_recent_channel_prompt_context(pool, &channel, 3)
                    .await
                    .unwrap();
                assert_eq!(pending.unwrap().kind, boundary.kind, "{case}");
                assert_eq!(pairs.len(), usize::from(case == "covered"), "{case}");
                if let Some(pair) = pairs.first() {
                    assert_eq!(pair.user_message, row.user_text);
                    assert_eq!(pair.assistant_message, saved[0].1);
                }
            }
        }
    }
    fixture.close().await;
}

#[tokio::test]
async fn native_claude_tool_offsets_persist_pg() {
    use crate::services::discord::session_runtime::remember_thread_parent_for_tests;
    use crate::services::tui_o::writer::input_facts::native::Projection;
    use sha2::{Digest, Sha256};

    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    let started_at = "2026-12-05T03:00:00.100Z";
    let prompt = |id, body, timestamp: Option<&str>| {
        json!({"type":"user","uuid":id,"sessionId":"native","timestamp":timestamp,
            "message":{"role":"user","content":body}})
    };
    let assistant = |id, block, timestamp: Option<&str>| {
        json!({"type":"assistant","uuid":id,"sessionId":"native","apiBlockIndex":0,
            "timestamp":timestamp,"message":{"id":id,"role":"assistant","content":[block]}})
    };
    let tool = |id, span_id: Option<&str>, timestamp| {
        assistant(
            id,
            json!({"type":"tool_use","id":span_id,"name":"Bash","input":{"command":"pwd"}}),
            timestamp,
        )
    };
    let close = json!({"type":"system","subtype":"turn_duration","sessionId":"native"});
    let cases = [
        (855601, "herdr", None, Some(started_at)),
        (855602, "tmux", Some(855600), Some(started_at)),
        (855603, "herdr", None, None),
    ];
    for (channel, host, parent, opener_time) in cases {
        let f = Fixture::at_target(
            fixture.root.join(format!("{channel}.json")),
            channel,
            true,
            json!({"host":host,"owner":"fixture-pane","root":"/tmp","execution_nonce":"incarnation-1"}),
        );
        let mut row = b2b_row(&f);
        if let Some(parent) = parent {
            let thread = ChannelId::new(channel);
            remember_thread_parent_for_tests(thread, ChannelId::new(parent));
            row.channel_name = Some(
                crate::services::discord::session_runtime::synthetic_thread_channel_name(
                    "fixture", thread,
                ),
            );
            inflight::save_inflight_state(&row).unwrap();
        }
        let source = f.ticket.source.as_ref().unwrap();
        let records = [
            prompt("before", "earlier prompt", Some("2026-12-05T02:59:00Z")),
            tool("earlier", Some("toolu_earlier"), Some(started_at)),
            close.clone(),
            prompt("own", "한국어 원본 입력", opener_time),
            tool("first", Some("toolu_first"), Some(started_at)),
            tool(
                "second",
                Some("toolu_second"),
                Some("2026-12-05T03:00:01.456Z"),
            ),
            tool("untimed", Some("toolu_untimed"), None),
            tool(
                "reversed",
                Some("toolu_reversed"),
                Some("2026-12-05T03:00:00.099999Z"),
            ),
            tool("unidentified", None, Some("2026-12-05T03:00:02.100Z")),
            assistant("answer", json!({"type":"text","text":"own answer"}), None),
            close.clone(),
            prompt("after", "later prompt", None),
            tool("later", Some("toolu_later"), None),
            close.clone(),
        ];
        let transcript: String = records.iter().map(|record| format!("{record}\n")).collect();
        std::fs::write(&source.transcript, &transcript).unwrap();

        let binding = SourceBinding {
            channel_id: channel,
            provider: ShadowProvider::Claude,
            source: SourceId {
                session_id: source.session_id.clone(),
                path: source.transcript.clone(),
                dev: source.file[0],
                ino: source.file[1],
            },
        };
        let hash = hex::encode(Sha256::digest(transcript.as_bytes()));
        let (_, projection) = Projection::reopen(binding, transcript.len() as u64, &hash).unwrap();
        let registrations = f.history.native_evidence_registrations_for_test().unwrap();
        let analysis = projection.unwrap().analyze(&registrations).unwrap();
        let [evidence] = analysis.evidence.as_slice() else {
            panic!("expected one verified run for {host} in {channel}: {analysis:?}");
        };
        let key = TurnKey::new(
            ChannelId::new(channel),
            row.user_msg_id,
            row.born_generation,
        )
        .with_episode_nonce(row.turn_nonce.as_deref());
        let settlement = durable(&f, evidence);
        record(&shared, &settlement, evidence, key, Some(&row), None).await;

        let events: serde_json::Value =
            sqlx::query_scalar("SELECT events_json FROM session_transcripts WHERE turn_id = $1")
                .bind(turn(&row))
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
        let tools = events
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"] == "tool_use");
        let actual: Vec<_> = tools
            .map(|event| {
                (
                    event.get("span_id").cloned(),
                    event.get("offset_ms").cloned(),
                )
            })
            .collect();
        let expected = [
            (Some("toolu_first"), Some(0)),
            (Some("toolu_second"), Some(1356)),
            (Some("toolu_untimed"), None),
            (Some("toolu_reversed"), None),
            (None, Some(2000)),
        ]
        .map(|(id, offset)| {
            (
                id.map(|id| json!(id)),
                opener_time.and(offset).map(|ms| json!(ms)),
            )
        });
        assert_eq!(actual, expected, "{host} in {channel}: {events}");
    }
    fixture.close().await;
}

#[tokio::test]
async fn native_completion_keeps_the_input_checkmark_across_reconciliation_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::turn_view_reconciler::{
        note_intake_turn_cleared, note_intake_turn_completed, sweep_orphan_tui_anchor_reactions,
    };
    use crate::services::tui_o::cutover::test_override::force_channels;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use std::collections::BTreeSet;

    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(2);
    let (f, id, owner, mut row) = fixture.primary(&shared, 1_430_000_000_000_008_487).await;
    row.runtime_kind = Some(ClaudeTui);
    inflight::save_inflight_state(&row).unwrap();
    let _owned = force_channels(&[(row.channel_id, ClaudeTui)]);
    let target = work_dispatch::queued_view(&fixture, &shared, &row);
    fixture
        .commit(&owner, &id, &f, &row, Some("restored answer"))
        .await;
    assert!(
        await_within(NativeEffectPorts::new(&shared).drive(&owner, &id), WAIT_CAP)
            .await
            .unwrap()
    );
    let cleared = on_disk(row.channel_id).is_none();
    let http = Arc::new(poise::serenity_prelude::Http::new("test-token"));
    for _ in 0..3 {
        await_within(
            sweep_orphan_tui_anchor_reactions(&shared, &ProviderKind::Claude),
            WAIT_CAP,
        )
        .await;
        // A late watcher commit can carry the captured turn after the native row is gone.
        assert!(
            await_within(
                note_intake_turn_completed(
                    &shared,
                    &http,
                    target.channel_id,
                    target.message_id,
                    row.born_generation,
                    "tmux_watcher_terminal_commit",
                ),
                WAIT_CAP,
            )
            .await
        );
    }
    assert!(
        await_within(
            note_intake_turn_cleared(
                &shared,
                &http,
                target.channel_id,
                target.message_id,
                row.born_generation,
                "clear",
            ),
            WAIT_CAP,
        )
        .await
    );

    let mut visible = BTreeSet::from(['⏳', '📬']);
    let mut checkmark_ops = Vec::new();
    for op in shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target == target)
    {
        if op.emoji == '✅' {
            checkmark_ops.push(op.add);
        }
        if op.add {
            visible.insert(op.emoji);
        } else {
            visible.remove(&op.emoji);
        }
    }
    let refusal = work_dispatch::classifier_refusal(&fixture).await;
    fixture.close().await;
    assert_eq!(
        refusal,
        (1, 0),
        "classifier refusal must retire only the waiting view"
    );
    assert!(
        cleared,
        "the restored turn completed and released its inflight row"
    );
    assert_eq!(
        checkmark_ops,
        [true],
        "the completed input's checkmark flickered"
    );
    assert_eq!(
        visible,
        BTreeSet::from(['✅']),
        "the first input still has stale reactions"
    );
}

#[tokio::test]
async fn native_8148_completion_empty_boot_ignores_watcher_mirror_and_retries_once_pg() {
    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    let channel = 81480520;
    let (f, id, owner, mut row) = fixture.primary(&shared, channel).await;
    let turn_id = turn(&row);
    row.terminal_delivery_committed = true;
    row.full_response = "wrong watcher outcome".into();
    row.user_text = "DISPATCH: unrelated native boot quote".into();
    row.input_origin_ids = vec!["native-receipt-origin".into()];
    inflight::save_inflight_state(&row).unwrap();
    let unavailable = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://fixture@127.0.0.1:1/unavailable")
        .unwrap();
    unavailable.close().await;
    assert!(
        !receipt_settle::record_or_stamp(
            Some(&unavailable),
            &row,
            crate::db::turns::TerminalOutcome::Completed,
        )
        .await
    );
    let row = on_disk(channel).unwrap();
    assert!(row.terminal_receipt.is_some());
    fixture.commit(&owner, &id, &f, &row, None).await;
    drop(owner);
    drop(shared);

    let shared = fixture.shared(2);
    assert!(!receipt_settle::settle_marked_row(&shared, &ProviderKind::Claude, channel).await);
    let (kept, _) = receipt_settle::settle_boot(&shared, vec![row.clone()]).await;
    assert!(kept.is_empty() && on_disk(channel).is_some());
    let before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM turns WHERE turn_id=$1 AND terminal_outcome IS NOT NULL",
    )
    .bind(&turn_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(before, 0);
    let owner = super::native_redesign_red::r3_channel(&shared, channel).await;
    let port = NativeEffectPorts::new(&shared);
    assert!(port.drive(&owner, &id).await.unwrap());
    let revision = owner.lock().await.settlement().revision();
    let origins: Vec<String> =
        sqlx::query_scalar("SELECT consumed_origin_ids FROM turns WHERE turn_id=$1")
            .bind(&turn_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(origins, row.input_origin_ids);
    assert!(port.drive(&owner, &id).await.unwrap());
    assert_eq!(owner.lock().await.settlement().revision(), revision);
    assert_eq!(transcript(&fixture.pool, &turn_id).await, None);
    assert!(on_disk(channel).is_none());
    fixture.close().await;
}

#[tokio::test]
async fn native_8148_fix1_boot_dynamic_channel_transcript_pg() {
    use crate::logging::pg_census::test_access::{acquire_census, census_pool};

    let fixture = CompletionFixture::new().await;
    let measured = census_pool(&fixture.db.database_url, 4).await;
    let open = |generation| {
        super::native_redesign_red::r3_boot(
            fixture.root.parent().unwrap(),
            &fixture.singleton,
            &measured,
            generation,
        )
    };
    let (dispatch, acquires) = acquire_census();
    let pool = &fixture.pool;
    for (index, (case, primary, channel_offset, records)) in [
        ("primary", "primary", 0, true),
        ("alias", "new-primary", 0, true),
        ("foreign", "foreign", 500, false),
        ("unregistered-key", "different-primary", 0, false),
    ]
    .into_iter()
    .enumerate()
    {
        let shared = open(1);
        let (f, attempt, owner, mut row) = fixture.primary(&shared, 81480530 + index as u64).await;
        let channel = ChannelId::new(row.channel_id);
        assert!(
            !shared.core.lock().await.sessions.contains_key(&channel),
            "{case}"
        );
        assert!(
            crate::services::discord::adk_session::registered_channel_fallback_name(
                channel,
                &ProviderKind::Claude,
            )
            .is_none(),
            "{case}"
        );
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id)
             VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3) RETURNING id",
        )
        .bind(format!("fixture-host:{primary}")).bind(&shared.token_hash)
        .bind((row.channel_id + channel_offset).to_string()).fetch_one(pool).await.unwrap();
        let key = format!("fixture-host:{case}");
        if case == "alias" {
            sqlx::query(
                "INSERT INTO session_key_aliases (session_key, session_id) VALUES ($1, $2)",
            )
            .bind(&key)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        }
        row.session_key = Some(key);
        let turn_id = turn(&row);
        inflight::save_inflight_state(&row).unwrap();
        fixture
            .commit(&owner, &attempt, &f, &row, Some("restored answer"))
            .await;
        drop(owner);
        drop(shared);
        let shared = open(2);
        let owner = super::native_redesign_red::r3_channel(&shared, row.channel_id).await;
        let driving = NativeEffectPorts::new(&shared);
        assert!(
            tracing::instrument::WithSubscriber::with_subscriber(
                driving.drive(&owner, &attempt),
                dispatch.clone()
            )
            .await
            .unwrap()
        );
        assert!(on_disk(row.channel_id).is_none());
        let stored = transcript(pool, &turn_id).await;
        if records {
            assert!(
                stored.is_some_and(|(body, context)| body.contains("restored answer") && context),
                "dynamic channel loses its transcript at boot: {case}"
            );
        } else {
            assert_eq!(stored, None, "{case}");
        }
    }
    measured.close().await;
    fixture.close().await;
    let paths = [
        "native_completion.scope",
        "native_completion.transcript",
        "native_completion.selector",
        "native_completion.receipt",
    ];
    assert_eq!(
        paths.map(|path| acquires(path) > 0),
        [true; 4],
        "native completion census attribution {paths:?}, unscoped={}",
        acquires("unscoped")
    );
}

/// A native turn leaves its run's session as the channel selector the next turn and a restart
/// resume; a user clear, a pane that moved on and another channel's row are left as they are.
#[test]
fn native_8261_completion_stores_the_run_session_as_channel_selector_pg() {
    use crate::db::session_transcripts::{
        clear_fence_pg_tests::CLEARED, record_recent_context_boundary,
    };
    use crate::services::tui_prompt_dedupe as dedupe;
    let _rotations = dedupe::lock_claude_session_rotations_for_tests();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build().unwrap().block_on(async {
            let fixture = CompletionFixture::new().await;
            let pool = &fixture.pool;
            for (i, case) in ["after-clear", "fresh", "boot", "cleared", "clear-boundary", "rotated", "foreign"].into_iter().enumerate() {
                let shared = fixture.shared(1);
                let channel_id = 82610500 + i as u64;
                let channel = ChannelId::new(channel_id);
                let channel_text = channel_id.to_string();
                let boundary = || record_recent_context_boundary(Some(pool), &channel_text, &CLEARED);
                let message = if case == "after-clear" {
                    boundary().await.unwrap();
                    let millis = chrono::Utc::now().timestamp_millis() + 1 - 1_420_070_400_000;
                    (millis as u64) << 22
                } else { channel_id + 1 };
                let target = json!({"host":"herdr","owner":"fixture-pane","root":fixture.root,"execution_nonce":"incarnation-1"});
                let (f, attempt, owner) = super::terminal::effect_fixture_at(
                    &shared, &fixture.root.join(format!("selector-{channel_id}.json")), channel_id, message, true, target,
                ).await;
                b2b_active(&f, &shared).await;
                let mut row = b2b_row(&f);
                let key = format!("fixture-host:{case}");
                let run = f.ticket.source.as_ref().unwrap().session_id.clone();
                let row_channel = channel_id + if case == "foreign" { 500 } else { 0 };
                sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)")
                    .bind(&key).bind(&shared.token_hash).bind(row_channel.to_string()).execute(pool).await.unwrap();
                row.session_key = Some(key.clone());
                row.tmux_session_name = Some(format!("pane-{case}"));
                inflight::save_inflight_state(&row).unwrap();
                if case != "boot" {
                    crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, case).await;
                    shared.core.lock().await.sessions.get_mut(&channel).unwrap().cleared = case == "cleared";
                }
                if case == "clear-boundary" {
                    boundary().await.unwrap();
                }
                if case == "rotated" {
                    dedupe::record_claude_session_rotation(dedupe::ClaudeSessionRotation {
                        tmux_session_name: "pane-rotated".into(),
                        old_session_id: Some(run.clone()),
                        old_output_path: String::new(),
                        old_last_offset: 0,
                        new_session_id: "moved-on".into(),
                        new_output_path: String::new(),
                        observed_drain_frontier: 0,
                        polls_without_drain_progress: 0,
                        selector_followed: false,
                        left_session_ids: Vec::new(),
                    });
                }
                fixture.commit(&owner, &attempt, &f, &row, Some("own answer")).await;
                let (shared, owner) = if case == "boot" {
                    drop(owner);
                    drop(shared);
                    let shared = fixture.shared(2);
                    let owner = super::native_redesign_red::r3_channel(&shared, channel_id).await;
                    (shared, owner)
                } else { (shared, owner) };
                let port = NativeEffectPorts::new(&shared);
                assert!(port.drive(&owner, &attempt).await.unwrap());
                if case == "after-clear" {
                    let revision = owner.lock().await.settlement().revision();
                    assert!(port.drive(&owner, &attempt).await.unwrap());
                    assert_eq!(owner.lock().await.settlement().revision(), revision);
                }
                let expected = match case {
                    "after-clear" | "fresh" | "boot" => Some(run),
                    "rotated" => Some("moved-on".to_string()),
                    _ => None,
                };
                let stored: (Option<String>, Option<String>) = sqlx::query_as("SELECT claude_session_id, raw_provider_session_id FROM sessions WHERE session_key = $1")
                    .bind(&key).fetch_one(pool).await.unwrap();
                assert_eq!(stored, (expected.clone(), expected.clone()), "{case}");
                let cached = shared.core.lock().await.sessions.get(&channel).and_then(|live| live.session_id.clone());
                assert_eq!(cached, expected.filter(|_| case != "boot"), "{case}");
            }
            fixture.close().await;
        });
}
