use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

const TMUX: &str = "AgentDesk-claude-routine-path-b";
const CHANNEL: u64 = 5_707_401;
const LATER_DISPATCH: &str = "dispatch-B-created-after-A";

fn row(user_msg_id: u64, turn_start_offset: u64) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Claude,
        CHANNEL,
        None,
        7,
        user_msg_id,
        user_msg_id + 1,
        "routine prompt".into(),
        None,
        Some(TMUX.into()),
        None,
        None,
        turn_start_offset,
    );
    state.turn_start_offset = Some(turn_start_offset);
    state
}

fn select<'a>(
    late: Option<&'a InflightTurnState>,
    pin: Option<&'a InflightTurnState>,
) -> Option<(u64, PathBSource)> {
    PathBRecord::select(late, pin, TMUX, 100)
        .map(|record| (record.state.user_msg_id, record.source))
}

#[test]
fn path_b_records_the_late_row_else_only_the_pin_of_this_committed_range() {
    let late = row(11, 10);
    let pin = row(22, 10);
    assert_eq!(
        select(Some(&late), Some(&pin)),
        Some((11, PathBSource::Late))
    );
    assert_eq!(select(None, Some(&pin)), Some((22, PathBSource::Pinned)));
    assert_eq!(select(None, None), None);

    let newer = row(33, 100);
    assert_eq!(
        select(None, Some(&newer)),
        None,
        "a turn starting at the range end is newer"
    );
    let mut other_tmux = row(44, 10);
    other_tmux.tmux_session_name = Some("AgentDesk-claude-other".into());
    assert_eq!(select(None, Some(&other_tmux)), None);
    let anchorless = row(0, 10);
    assert_eq!(select(None, Some(&anchorless)), None);
    let mut synthetic = row(55, 10);
    synthetic.rebind_origin = true;
    assert_eq!(select(None, Some(&synthetic)), None);
}

#[test]
fn path_b_work_custody_requires_a_structured_id_on_the_held_row() {
    let mut prefix = row(100, 10);
    prefix.user_text = "DISPATCH: prefix-only".into();
    let mut explicit = row(200, 10);
    explicit.dispatch_id = Some("native-work".into());
    for (pin_held, late_held) in [(false, false), (false, true), (true, false), (true, true)] {
        assert!(!native_owns_work(
            (pin_held, Some(&prefix)),
            (late_held, Some(&prefix))
        ));
        assert_eq!(
            native_owns_work((pin_held, Some(&explicit)), (late_held, Some(&prefix))),
            pin_held
        );
        assert_eq!(
            native_owns_work((pin_held, Some(&prefix)), (late_held, Some(&explicit))),
            late_held
        );
    }
}

async fn create_pool() -> (
    crate::dispatch::test_support::DispatchPostgresTestDb,
    sqlx::PgPool,
) {
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "agentdesk_path_b_dispatch_5707",
        "watcher path b dispatch attribution",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    (db, pool)
}

async fn stored(pool: &sqlx::PgPool, user_msg_id: u64) -> (Option<String>, String) {
    sqlx::query_as::<_, (Option<String>, String)>(
        "SELECT dispatch_id, assistant_message FROM session_transcripts WHERE turn_id = $1",
    )
    .bind(format!("discord:{CHANNEL}:{user_msg_id}"))
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn persist(pool: &sqlx::PgPool, record: &PathBRecord<'_>, fallback_called: &AtomicBool) {
    record
        .persist_transcript(
            PathBTranscript {
                pool: Some(pool),
                channel_id: ChannelId::new(CHANNEL),
                provider: &ProviderKind::Claude,
                agent_id: None,
                assistant_message: "watcher body",
                events: &[],
                channel_effects: crate::services::discord::scheduled_turn::ChannelEffects::Allowed,
                completion_range: ("", 0),
                settle_pin: None,
                native_held: (false, false),
                herdr_held: false,
            },
            || {
                fallback_called.store(true, Ordering::SeqCst);
                async { Some(LATER_DISPATCH.to_string()) }
            },
        )
        .await;
}

fn marked(user_msg_id: u64, start: u64, turn_id: Option<&str>) -> InflightTurnState {
    let mut state = row(user_msg_id, start);
    state.scheduled = match turn_id {
        Some(turn_id) => crate::services::discord::scheduled_turn::ScheduledTurnMark::Scheduled {
            turn_id: turn_id.to_string(),
            isolated: true,
            outcome: None,
        },
        None => crate::services::discord::scheduled_turn::ScheduledTurnMark::NotScheduled,
    };
    state
}
