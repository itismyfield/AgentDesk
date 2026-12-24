use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tracing::Instrument;

use super::terminal_handler::native_supply::{native_completion::RunFold, native_terminal::stamp};
use super::{ChannelId, SharedData};
use crate::domain::human_input::native_source::Source;
use crate::services::discord::settings::resolve_role_binding;
use adk_runtime::services::transcript_view::{LiveTranscriptView, TranscriptView};

const NOTICE_INTERVAL: Duration = Duration::from_secs(1);
const NOTIFY: &str = "SELECT adk_notify_dashboard('turn', $1::text, NULL, $2::text, NULL,
        jsonb_build_object('agent_id', $3::text, 'channel_id', $4::text, 'running', $5::bool))
     WHERE NOT EXISTS (SELECT 1 FROM session_transcripts WHERE turn_id = $1::text)";

type SharedSlot = Arc<Mutex<Option<Slot>>>;
type Announced = Vec<(String, Option<String>)>;

static SLOTS: LazyLock<Mutex<HashMap<(u64, String), SharedSlot>>> = LazyLock::new(Mutex::default);
static PULSES: LazyLock<Mutex<HashMap<u64, Pulse>>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct Pulse {
    armed: bool,
    changed: bool,
    announced: Announced,
}

struct Slot {
    source: Source,
    start: u64,
    through: u64,
    fold: RunFold,
    marks: Vec<(u64, usize)>,
}

struct Run {
    source: Source,
    row: u64,
    start: u64,
    end: Option<u64>,
}

struct RunningTurn {
    channel: u64,
    message: u64,
    turn_id: String,
    execution: Value,
    run: Option<Run>,
}

struct Reading {
    events: Value,
    answer: String,
    revision: u64,
    known: Option<usize>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn running(shared: &SharedData, channel: u64) -> Vec<RunningTurn> {
    let owners = shared.restart.native_channel_owners.get();
    let Some(owner) = owners.and_then(|owners| owners.opened(channel)) else {
        return Vec::new();
    };
    let store = owner.lock().await;
    let mut turns: Vec<_> = store
        .settlement()
        .attempts()
        .filter(|(_, attempt)| attempt.phase.holds_turn())
        .filter_map(|(_, attempt)| {
            let ticket = attempt.attribution.as_ref()?.native_ticket()?;
            let episode = ticket.owning_episode?;
            let run = ticket.source.and_then(|source| {
                let receipt = attempt.phase.receipts()?.values().next()?;
                (receipt.row < receipt.end
                    && source.transcript.to_str() == Some(receipt.source.path.as_str())
                    && source.file[1] == receipt.source.ino)
                    .then(|| Run {
                        source,
                        row: receipt.row,
                        start: receipt.end,
                        end: (attempt.phase.outcome())
                            .and_then(|outcome| outcome.range)
                            .map(|[_, end]| end),
                    })
            });
            Some(RunningTurn {
                channel,
                message: episode.user_message_id,
                turn_id: crate::db::turns::discord_turn_id(channel, episode.user_message_id),
                execution: serde_json::json!(episode.extra.get("execution")),
                run,
            })
        })
        .collect();
    turns.sort_by_key(|turn| turn.message);
    turns
}

fn codex_opener(run: &Run, file: &File) -> std::io::Result<Option<u64>> {
    let mut reader = BufReader::new(file);
    let mut at = run.source.offset;
    reader.seek(SeekFrom::Start(at))?;
    let mut rows = reader.take(run.row.saturating_sub(at));
    let (mut opener, mut line) = (None, Vec::new());
    while rows.read_until(b'\n', &mut line)? > 0 {
        if serde_json::from_slice::<Value>(&line)
            .is_ok_and(|row| row["payload"]["type"] == "task_started")
        {
            opener = Some(at);
        }
        at += line.len() as u64;
        line.clear();
    }
    Ok(opener)
}

impl Run {
    fn read(&self, slot: &Mutex<Option<Slot>>, after: Option<u64>) -> Result<Reading, String> {
        let mut held = lock(slot);
        let file = File::open(&self.source.transcript).map_err(|error| error.to_string())?;
        let stamp = stamp(&self.source, &file)?;
        let end = self.end.unwrap_or(stamp.len);
        if stamp.ino != self.source.file[1] || end < self.start || stamp.len < end {
            return Err("running turn source changed".into());
        }
        let current = held.take().filter(|slot| {
            slot.source == self.source && slot.start == self.start && slot.through <= end
        });
        let mut current = match current {
            Some(slot) => slot,
            None => {
                let opener = match self.source.provider.as_str() {
                    "codex" => codex_opener(self, &file).map_err(|error| error.to_string())?,
                    _ => Some(self.row),
                };
                Slot {
                    source: self.source.clone(),
                    start: self.start,
                    through: self.start,
                    fold: RunFold::open(&self.source, opener, (self.start, end), &file)?,
                    marks: vec![(self.start, 0)],
                }
            }
        };
        let unread = (current.through, end);
        let through = current.fold.read(unread, self.end.is_some(), &file)?;
        if through > current.through {
            current.through = through;
            current.marks.push((through, current.fold.events().len()));
        }
        let known = after.and_then(|after| {
            let index = current.marks.binary_search_by_key(&after, |mark| mark.0);
            index.ok().map(|index| current.marks[index].1)
        });
        let reading = Reading {
            events: serde_json::to_value(current.fold.events())
                .map_err(|error| error.to_string())?,
            answer: current.fold.answer(),
            revision: through,
            known,
        };
        *held = Some(current);
        Ok(reading)
    }
}

impl RunningTurn {
    fn text(&self, name: &str) -> Option<String> {
        self.execution[name].as_str().map(str::to_owned)
    }

    fn started_at(&self) -> Option<String> {
        const FORMAT: &str = "%Y-%m-%d %H:%M:%S";
        let local =
            chrono::NaiveDateTime::parse_from_str(&self.text("started_at")?, FORMAT).ok()?;
        let started = local.and_local_timezone(chrono::Local).earliest()?;
        Some(started.to_utc().format(FORMAT).to_string())
    }

    fn agent_id(&self) -> Option<String> {
        let name = self.execution["channel_name"].as_str();
        resolve_role_binding(ChannelId::new(self.channel), name).map(|role| role.role_id)
    }

    fn view(
        &self,
        provider: &str,
        slot: &Mutex<Option<Slot>>,
        after: Option<u64>,
    ) -> Result<LiveTranscriptView, String> {
        let reading = match &self.run {
            Some(run) => run.read(slot, after)?,
            None => Reading {
                events: Value::Array(Vec::new()),
                answer: String::new(),
                revision: 0,
                known: None,
            },
        };
        let turn = TranscriptView {
            turn_id: self.turn_id.clone(),
            session_key: self.text("session_key"),
            channel_id: Some(self.channel.to_string()),
            provider: Some(provider.to_owned()),
            user_message: self.text("user_text").unwrap_or_default(),
            assistant_message: reading.answer,
            events: reading.events,
            created_at: self.started_at().unwrap_or_default(),
            ..TranscriptView::default()
        };
        Ok(LiveTranscriptView::new(
            turn,
            reading.revision,
            reading.known,
        ))
    }
}

pub async fn read(
    shared: &SharedData,
    channel: u64,
    after: Option<u64>,
) -> Result<Vec<LiveTranscriptView>, String> {
    let turns = running(shared, channel).await;
    if turns.is_empty() {
        return Ok(Vec::new());
    }
    let turns: Vec<_> = {
        let mut slots = lock(&SLOTS);
        turns
            .into_iter()
            .map(|turn| {
                let key = (channel, turn.turn_id.clone());
                let slot = slots.entry(key).or_default().clone();
                (turn, slot)
            })
            .collect()
    };
    let provider = shared.provider.as_str().to_owned();
    tokio::task::spawn_blocking(move || {
        turns
            .iter()
            .map(|(turn, slot)| turn.view(&provider, slot, after))
            .collect()
    })
    .await
    .map_err(|error| error.to_string())?
}

pub fn changed(shared: &Arc<SharedData>, channel: u64) {
    let mut pulses = lock(&PULSES);
    let pulse = pulses.entry(channel).or_default();
    pulse.changed = true;
    if std::mem::replace(&mut pulse.armed, true) {
        return;
    }
    drop(pulses);
    let shared = Arc::downgrade(shared);
    tokio::spawn(async move {
        while let Some(before) = due(channel) {
            let Some(shared) = shared.upgrade() else {
                lock(&PULSES).remove(&channel);
                return;
            };
            let announced = announce(&shared, channel, before).await;
            drop(shared);
            if let Some(pulse) = lock(&PULSES).get_mut(&channel) {
                pulse.announced = announced;
            }
            tokio::time::sleep(NOTICE_INTERVAL).await;
        }
    });
}

fn due(channel: u64) -> Option<Announced> {
    let mut pulses = lock(&PULSES);
    let pulse = pulses.get_mut(&channel)?;
    if std::mem::take(&mut pulse.changed) {
        return Some(std::mem::take(&mut pulse.announced));
    }
    pulse.armed = false;
    if pulse.announced.is_empty() {
        pulses.remove(&channel);
    }
    None
}

async fn announce(shared: &SharedData, channel: u64, before: Announced) -> Announced {
    let live: Announced = (running(shared, channel).await.iter())
        .map(|turn| (turn.turn_id.clone(), turn.agent_id()))
        .collect();
    let holds = |turns: &Announced, id: &str| turns.iter().any(|(turn, _)| turn == id);
    lock(&SLOTS).retain(|(at, id), _| *at != channel || holds(&live, id));
    let Some(pool) = shared.pg_pool.as_ref() else {
        return live;
    };
    let current = live.iter().map(|turn| {
        let known = holds(&before, &turn.0);
        (turn, if known { "updated" } else { "created" })
    });
    let ended = before.iter().filter(|turn| !holds(&live, &turn.0));
    for ((turn_id, agent_id), op) in current.chain(ended.map(|turn| (turn, "deleted"))) {
        let sent = sqlx::query(NOTIFY)
            .bind(turn_id)
            .bind(op)
            .bind(agent_id)
            .bind(channel.to_string())
            .bind(op != "deleted")
            .execute(pool)
            .instrument(crate::logging::pg_census::path("live_turn.notice"))
            .await;
        if let Err(error) = sent {
            tracing::warn!(channel_id = channel, %error, "running turn change not announced");
        }
    }
    live
}

#[cfg(test)]
#[path = "live_turn_tests.rs"]
mod tests;
