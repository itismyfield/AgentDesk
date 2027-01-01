use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::Utc;
use futures::future::BoxFuture;
use serde_json::json;
use sqlx::PgPool;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep, timeout};

use super::model::is_agy_question;
use super::registry::{CoreExecution, core_host, hosted_kinds};
use super::surface_policy::{current_mode, mode};
use super::terminal_choice::{Mode, Restored, SwitchInProgress, changing, choices, switch_mode};
use super::thread_host::{
    PolicyHost, install_choices, local_child_executor, order, parent_policy_for, registration,
    switch_resume, switching,
};
use super::thread_launch::{host_of, running_mode};
use super::{HostKind, HostResumeObservation};
use crate::config::session_hosts::boot::{ChannelEndpoint, local_cores, local_node};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedRecord, LIVE, list_local_rows_pg, list_local_unplaced_pg,
};
use crate::domain::host_observation::EffortResume;
use crate::domain::provider::ProviderKind;
use crate::services::message_outbox::{
    LIFECYCLE_NOTIFIER_SOURCE, OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
};
use crate::services::runtime_store::channel_prefs::{
    Asked, TerminalMove, asked_moves, begin_terminal_move, change_surface, clear_move_field,
    end_asked_move, end_terminal_move, restore_surfaces, terminal_moves, terminals,
};

const SETTLE_WAIT: Duration = Duration::from_secs(120);
const UNOPENED: (&str, &str) = (
    "mode_pending",
    "아직 열리지 않았어요. 다음 글이 전환을 이어 가요.",
);

pub async fn restore_choices(pool: &PgPool) -> Result<(), String> {
    let restored = match local_node().filter(|_| !local_cores().is_empty()) {
        Some(node) => restore(pool, node).await,
        None => Ok(()),
    };
    super::terminal_choice::restored(restored)?;
    for (channel, asked) in asked_moves(pool).await? {
        if local_node().as_ref() == Some(&asked.node) {
            let pool = pool.clone();
            tokio::spawn(async move {
                if let Err(error) = tell_unopened(&pool, channel, asked).await {
                    tracing::warn!(channel, error, "a restored switch notice was not queued");
                }
            });
        }
    }
    Ok(())
}

async fn tell_unopened(pool: &PgPool, channel: u64, asked: Asked) -> Result<(), String> {
    let waited = (Utc::now() - asked.at).to_std().unwrap_or_default();
    sleep(SETTLE_WAIT.saturating_sub(waited)).await;
    let still = asked_moves(pool).await?.get(&channel) == Some(&asked);
    if !still || switch_mode(channel).is_none() {
        return Ok(());
    }
    let key = asked.at.to_rfc3339();
    let notice = (channel, asked.provider.as_str(), key.as_str());
    tell(pool, notice, "tuimode.pending", UNOPENED.1).await
}

pub async fn tell(
    pool: &PgPool,
    (channel, provider, key): (u64, &str, &str),
    reason: &str,
    content: &str,
) -> Result<(), String> {
    let message = OutboxMessage {
        target: &format!("channel:{channel}"),
        content,
        bot: provider,
        source: LIFECYCLE_NOTIFIER_SOURCE,
        reason_code: Some(reason),
        session_key: Some(&format!("tuimode:{channel}:{key}")),
    };
    let queued = enqueue_outbox_pg_returning_id_with_persistent_dedupe(pool, message).await;
    queued.map(drop).map_err(|error| error.to_string())
}

pub async fn interrupted(
    pool: &PgPool,
    provider: &ProviderKind,
) -> Result<Vec<(u64, Mode, Asked)>, String> {
    let mut asked = asked_moves(pool).await?;
    let moves = terminal_moves(pool).await?.into_iter();
    Ok(moves
        .filter_map(|(channel, moved)| {
            let (mode, asked) = (moved.ok()?.mode?, asked.remove(&channel)?);
            let here = Some(&asked.node) == local_node().as_ref();
            let waits = here && asked.provider == provider.as_str();
            (waits && switch_mode(channel).is_none()).then_some((channel, mode, asked))
        })
        .collect())
}

pub async fn restore_mode(pool: &PgPool, channel: u64) -> Result<(), String> {
    let withheld = choices().unread.is_some();
    match withheld {
        true => restore_choices(pool).await?,
        false => reread(pool, local_node().as_deref(), Some(channel)).await?,
    }
    mode(&ProviderKind::Claude, channel).map(drop)
}

async fn reread(pool: &PgPool, node: Option<&str>, only: Option<u64>) -> Result<(), String> {
    restore_surfaces(pool, |mut saved| async move {
        let mut moves = HashMap::new();
        for (channel, moved) in terminal_moves(pool).await? {
            match moved {
                Ok(moved) => drop(moves.insert(channel, moved)),
                Err(error) => drop(saved.modes.insert(channel, Err(error))),
            }
        }
        if let Some(node) = node {
            read_moves(pool, node, only, moves, &mut saved).await?;
        }
        Ok(saved)
    })
    .await
}

fn registered(name: &str) -> Option<HostKind> {
    hosted_kinds().find(|kind| kind.as_str() == name)
}

async fn restore(pool: &PgPool, node: String) -> Result<(), String> {
    let saved = terminals(pool).await?.into_iter();
    let known = |(channel, host): (u64, String)| Some((channel, registered(&host)?));
    install_choices(saved.filter_map(known).collect());
    reread(pool, Some(&node), None).await
}

async fn live_sessions(
    pool: &PgPool,
    node: &str,
    only: Option<u64>,
) -> Result<Vec<(u64, HostKind, Box<HostedExecution>)>, String> {
    let mut rows = list_local_rows_pg(pool, node, LIVE).await?;
    rows.extend(list_local_unplaced_pg(pool, node, "pending").await?);
    let mut live = Vec::new();
    for row in rows {
        if let HostedRecord::Known(r) = row.record
            && let Some(host) = host_of(&r)
            && let Ok(id) = r.owner.channel_id.parse()
            && only.is_none_or(|ch| id == ch)
            && !matches!(super::registry::execution_ended(&r).await, Ok(Some(true)))
        {
            live.push((id, host, r));
        }
    }
    Ok(live)
}

async fn read_moves(
    pool: &PgPool,
    node: &str,
    only: Option<u64>,
    mut moves: HashMap<u64, TerminalMove>,
    saved: &mut Restored,
) -> Result<(), String> {
    moves.retain(|channel, _| only.is_none_or(|only| only == *channel));
    saved.settled = only.filter(|channel| !moves.contains_key(channel));
    let live = saved.live.insert(choices().live.clone());
    live.retain(|(id, _), _| only.is_some_and(|ch| ch != *id));
    for (id, host, r) in live_sessions(pool, node, only).await? {
        live.insert((id, r.owner.provider.clone()), (host, running_mode(&r)));
    }
    let asked = asked_moves(pool).await?;
    for (channel, mut moved) in moves {
        moved.provider = asked
            .get(&channel)
            .map_or(moved.provider, |a| a.provider.clone());
        let original = moved.resume.as_ref().and_then(|m| m.original.as_ref());
        if original.is_some_and(|at| at.node != node) {
            continue;
        }
        let Some(host) = registered(&moved.host) else {
            continue;
        };
        let now = live.get(&(channel, moved.provider.clone()));
        if let Some(asked) = asked.get(&channel).filter(|a| a.changed && a.node == node)
            && let Some(mode) = moved.mode.filter(|mode| now == Some(&(host, *mode)))
            && only.is_none()
            && original.is_none()
        {
            change_surface(pool, channel, |surface| {
                (surface.mode, surface.applied) = (Some(mode), mode);
            })
            .await?;
            end_asked_move(pool, channel, asked).await?;
            saved.modes.insert(channel, Ok(Some(mode)));
            continue;
        }
        let stayed =
            now.is_some_and(|(now, mode)| *now != host || moved.mode.is_some_and(|m| m != *mode));
        if original.is_some() || !stayed {
            saved.moving.insert(channel, moved.on(host));
        } else if only.is_none() && (moved.mode.is_none() || !asked.contains_key(&channel)) {
            end_terminal_move(pool, channel, None).await?;
        }
    }
    Ok(())
}

pub async fn forget_conversation(pool: &PgPool, channel: u64) -> Result<(), String> {
    let Some(host) = switching(channel).filter(|_| switch_resume(channel).is_some()) else {
        return Ok(());
    };
    clear_move_field(pool, channel, "resume").await?;
    forget_cached_conversation(channel, host);
    Ok(())
}

pub fn forget_cached_conversation(channel: u64, host: HostKind) {
    if let Some(moved) = changing().switching.get_mut(&channel)
        && moved.host == host
    {
        moved.resume = None;
    }
}

pub type Opening = BoxFuture<'static, Result<bool, String>>;
pub type Opener = Box<dyn FnOnce() -> Opening + Send>;

enum Goal<'a> {
    Engine(&'a str, Option<ChannelEndpoint>, bool),
    Mode(Mode, bool),
}

pub struct Switch {
    pub outcome: Arc<Outcome>,
    open: Option<Opener>,
    pool: PgPool,
    told: Option<String>,
    was_screen: bool,
    new: bool,
    pub order: u64,
    _order: tokio::sync::OwnedMutexGuard<()>,
}

pub struct Outcome {
    provider: ProviderKind,
    channel: u64,
    host: HostKind,
    pub mode: Option<Mode>,
    begun: AtomicBool,
    pub waiting: AtomicBool,
    reply: OnceLock<(&'static str, String)>,
}

pub struct Moving(Switch, TerminalMove);

impl Moving {
    pub async fn settle(self, ended: bool) {
        let outcome = &self.0.outcome;
        let channel = outcome.channel;
        if ended {
            changing()
                .switching
                .insert(channel, self.1.on(outcome.host));
            outcome.begun.store(true, Ordering::Release);
            let (Some(open), Some(wanted)) = (self.0.open, outcome.mode) else {
                return;
            };
            let opened = timeout(SETTLE_WAIT, tokio::spawn(async move { open().await })).await;
            let reply = match opened {
                Ok(Ok(Err(why))) if is_agy_question(&why) => ("confirmation_required", why),
                Ok(Ok(Ok(lost))) => outcome.mode_response(wanted, Some(lost)),
                failed => {
                    tracing::warn!(channel, ?failed, "the new mode opening did not complete");
                    outcome.mode_response(wanted, None)
                }
            };
            if reply.0 == UNOPENED.0
                && let Err(error) = clear_move_field(&self.0.pool, channel, "asked").await
            {
                tracing::warn!(channel, error, "an answered switch may be told again");
            }
            let _ = outcome.reply.set(reply);
            return;
        }
        let pool = &self.0.pool;
        let undone = match switching(channel) {
            Some(host) if registration(channel).is_some() => {
                let moved = TerminalMove {
                    provider: outcome.provider.as_str().into(),
                    host: host.as_str().into(),
                    resume: switch_resume(channel),
                    was_screen: false,
                    mode: None,
                };
                begin_terminal_move(pool, channel, &moved).await
            }
            _ => end_terminal_move(pool, channel, None).await,
        };
        if let Err(error) = undone {
            tracing::warn!(channel, error, "an unmade move is kept");
        }
    }
}

type At<'a> = (Option<&'a PgPool>, &'a ProviderKind, u64);

impl Switch {
    pub async fn save_first_mode(
        pool: &PgPool,
        channel: u64,
        provider: &ProviderKind,
        wanted: Mode,
        lookup: impl Future<Output = HostedLookup>,
    ) -> Result<bool, String> {
        let _order = order(channel).await;
        SwitchInProgress::check(channel).map_err(|e| e.to_string())?;
        if local_child_executor(channel, provider.as_str()).is_none() {
            return Ok(false);
        }
        match lookup.await {
            HostedLookup::Missing => {}
            HostedLookup::Found(_) => return Ok(false),
            error => {
                tracing::warn!(channel, ?error, "tuimode execution lookup failed");
                return Err("현재 대화를 확인하지 못했어요".into());
            }
        }
        let save = change_surface(pool, channel, |surface| surface.mode = Some(wanted));
        save.await.map_err(|error| {
            tracing::warn!(channel, error, "could not save the first mode");
            "모드를 저장하지 못했어요"
        })?;
        changing().modes.insert(channel, Ok(Some(wanted)));
        Ok(true)
    }

    pub fn already_running(engine: &str) -> String {
        format!("이미 {engine}에서 실행해요")
    }

    pub async fn admit(
        at: At<'_>,
        engine: &str,
        conversation: Option<String>,
        agy_screen: bool,
    ) -> Result<Self, String> {
        let core = (local_cores().into_iter()).find(|core| core.host.label() == engine);
        Self::admit_to(at, Goal::Engine(engine, core, agy_screen), conversation).await
    }

    pub async fn admit_mode(
        at: At<'_>,
        (mode, keeps_old): (Mode, bool),
        conversation: Option<String>,
        open: Opener,
    ) -> Result<Self, String> {
        let mut switch = Self::admit_to(at, Goal::Mode(mode, keeps_old), conversation).await?;
        switch.open = Some(open);
        Ok(switch)
    }

    async fn admit_to(
        (pool, provider, channel): At<'_>,
        goal: Goal<'_>,
        conversation: Option<String>,
    ) -> Result<Self, String> {
        let agy = *provider == ProviderKind::Antigravity
            && matches!(goal, Goal::Mode(..) | Goal::Engine(_, _, true));
        if !agy && !provider.supports_tui_hosting() {
            let provider = provider.as_str();
            return Err(format!("{provider} 채널은 터미널 엔진을 쓰지 않아요"));
        }
        let (engine, chosen, wanted) = match goal {
            Goal::Engine(engine, core, _) => (engine, core, None),
            Goal::Mode(wanted, keeps_old) => ("", None, Some((wanted, keeps_old))),
        };
        let _order = order(channel).await;
        if wanted.is_some() {
            SwitchInProgress::check(channel).map_err(|e| e.to_string())?;
        } else if switch_mode(channel).is_some() {
            return Err(SwitchInProgress.to_string());
        }
        let now = match parent_policy_for(channel, provider.as_str()) {
            PolicyHost::Hosted { endpoint, .. } => endpoint,
            PolicyHost::Unconfigured if wanted.is_some() => {
                return Err("이 채널에서 대화할 컴퓨터를 `/node`로 선택해 주세요".into());
            }
            PolicyHost::Unconfigured => return Err("이 채널에는 세션 호스트가 없어요".into()),
            PolicyHost::Unknown(why) => {
                tracing::warn!(channel, %why, "terminal host lookup failed");
                return Err("현재 세션을 확인하지 못했어요".into());
            }
        };
        let here = chosen.as_ref().map(|core| core.execution_node.clone());
        if here.or_else(local_node).as_ref() != Some(&now.execution_node) {
            return Err(format!("이 채널은 {}에서 실행해요", now.execution_node));
        }
        if wanted.is_none() && chosen.is_none() {
            return Err(format!("이 노드에 {engine} 소켓이 설정되어 있지 않아요"));
        }
        match (wanted, &chosen) {
            (_, Some(core)) if now.host == core.host => {
                return Err(Self::already_running(engine));
            }
            (Some((wanted, old)), _) if current_mode(provider, channel, old)? == wanted => {
                let ending = if wanted == Mode::Tui {
                    "예요"
                } else {
                    "이에요"
                };
                return Err(format!("현재 설정은 ‘{}’{ending}", wanted.label()));
            }
            _ => {}
        }
        let core = chosen.unwrap_or(now);
        let pool = pool.ok_or("저장소를 열 수 없어요")?;
        let live = live_sessions(pool, &core.execution_node, Some(channel)).await?;
        if matches!(wanted, Some((Mode::Tui, _)))
            && live.iter().any(|(_, _, r)| {
                r.owner.provider != provider.as_str() && running_mode(r) == Mode::Tui
            })
        {
            return Err(
                "앞 AI 의 터미널에서 일이 아직 돌고 있어요. 끝난 뒤 다시 켜 주세요.".into(),
            );
        }
        let running = (live.into_iter())
            .find(|(at, _, record)| *at == channel && record.owner.provider == provider.as_str())
            .filter(|(_, _, record)| !record.is_recorded());
        let was_screen = !agy && wanted.is_none() && running.is_some();
        let running = running.and_then(|(_, _, record)| CoreExecution::of(&record));
        let (host, socket, engine) = (core.host, core.socket_path, core.host.label());
        let (provider, asked) = (provider.clone(), provider.clone());
        let looked = spawn_blocking(move || {
            let told = running.map_or(Ok(None), |running| told(&running, &provider))?;
            if told.is_some() && conversation.is_some() && told != conversation {
                return Err("실행 중인 세션이 저장된 것과 다른 대화를 열고 있어요".into());
            }
            let core = core_host(host, &socket)
                .map_err(|why| {
                    tracing::warn!(channel, engine, %why, "terminal host open failed");
                    "현재 세션을 확인하지 못했어요"
                })?
                .filter(|core| core.capabilities().create);
            let answer = core.ok_or("세션을 만들 수 없는 호스트예요")?.answers();
            answer.map_err(|why| {
                tracing::warn!(channel, engine, ?why, "terminal host did not answer");
                if wanted.is_some() {
                    "현재 세션을 확인하지 못했어요".into()
                } else {
                    format!("{engine}이(가) 응답하지 않아요")
                }
            })?;
            Ok::<_, String>(told)
        });
        Ok(Self {
            outcome: Arc::new(Outcome {
                provider: asked,
                channel,
                host,
                mode: wanted.map(|(wanted, _)| wanted),
                begun: AtomicBool::default(),
                waiting: AtomicBool::default(),
                reply: OnceLock::new(),
            }),
            open: None,
            pool: pool.clone(),
            told: looked.await.map_err(|error| error.to_string())??,
            was_screen,
            new: matches!(wanted, Some((Mode::Tui, true))),
            order: 0,
            _order,
        })
    }

    pub async fn begin(mut self, mut resume: Option<EffortResume>) -> Result<Moving, String> {
        if let (Some(resume), Some(told)) = (&mut resume, self.told.take()) {
            resume.native_session = told;
        }
        let resume = registration(self.outcome.channel).or(resume);
        let moved = TerminalMove {
            provider: self.outcome.provider.as_str().into(),
            host: self.outcome.host.as_str().into(),
            resume,
            mode: self.outcome.mode,
            was_screen: self.was_screen,
        };
        let mut saved = json!(moved);
        saved["asked"] = json!({
            "node": local_node(),
            "provider": self.outcome.provider.as_str(),
            "at": Utc::now(),
            "new": self.new,
            "order": self.order,
        });
        begin_terminal_move(&self.pool, self.outcome.channel, &saved).await?;
        Ok(Moving(self, moved))
    }
}

impl Outcome {
    pub fn subject(&self) -> &'static str {
        match self.mode {
            Some(_) => "모드를",
            None => "터미널 엔진을",
        }
    }

    pub fn report(&self) -> &'static str {
        self.reply.get().map_or("answered", |reply| reply.0)
    }

    pub fn succeeded(&self) -> bool {
        self.begun.load(Ordering::Acquire) && matches!(self.report(), "answered" | "mode_confirmed")
    }

    pub fn cleanup_failed(&self, why: &str) -> String {
        let response = self
            .reply
            .get_or_init(|| match mode(&self.provider, self.channel) {
                Ok(next) => (
                    match next {
                        Mode::Tui => "mode_cleanup_failed_next_tui",
                        Mode::Stream => "mode_cleanup_failed_next_stream",
                    },
                    format!(
                        "모드를 바꾸지 않았어요. {why} 다음 글은 {}에서 이어 가요.",
                        next.label()
                    ),
                ),
                Err(_) => (
                    "mode_cleanup_failed_unreadable",
                    format!("모드를 바꾸지 않았어요. {why} 다음 글이 어느 방식으로 열릴지 확인하지 못했어요."),
                ),
            });
        response.1.clone()
    }

    fn mode_response(&self, wanted: Mode, lost: Option<bool>) -> (&'static str, String) {
        if switching(self.channel).is_some() {
            return (UNOPENED.0, UNOPENED.1.into());
        }
        let (to, it, mismatch) = match wanted {
            Mode::Tui => ("화면 모드로", "화면 모드를", "wanted_tui_got_stream"),
            Mode::Stream => (
                "공식 통신 방식으로",
                "공식 통신 방식을",
                "wanted_stream_got_tui",
            ),
        };
        match mode(&self.provider, self.channel) {
            Ok(now) if now == wanted && lost.is_none() => (
                "mode_confirmed",
                format!("{to} 바꿨어요. 이전 대화가 이어졌는지는 확인하지 못했어요."),
            ),
            Ok(now) if now == wanted && lost == Some(true) => (
                "answered",
                format!("{to} 바꿨어요. 이전 대화를 이어 갈 수 없어 새 대화로 시작해요."),
            ),
            Ok(now) if now == wanted => ("answered", format!("{to} 바꿨어요.")),
            Ok(now) => (
                mismatch,
                format!(
                    "⚠ {it} 열지 못했어요. 다음 글은 {}에서 이어 가요.",
                    now.label()
                ),
            ),
            Err(_) => (
                "mode_unreadable",
                "⚠ 저장된 모드를 확인하지 못했어요.".into(),
            ),
        }
    }

    pub async fn response(&self) -> Option<String> {
        if !self.begun.load(Ordering::Acquire) {
            return None;
        }
        if self.mode.is_some() {
            return self.reply.get().map(|reply| reply.1.clone());
        }
        let engine = self.host.label();
        if !self.waiting.load(Ordering::Acquire) && switching(self.channel) == Some(self.host) {
            return Some(format!("다음 글부터 {engine}에서 이어 가요."));
        }
        let until = Instant::now() + SETTLE_WAIT;
        while switching(self.channel) == Some(self.host) && Instant::now() < until {
            sleep(Duration::from_millis(500)).await;
        }
        if switching(self.channel).is_some() {
            return Some(format!(
                "{engine} 세션이 아직 열리지 않았어요. 다음 글이 전환을 이어 가요."
            ));
        }
        Some(
            match parent_policy_for(self.channel, self.provider.as_str()) {
                PolicyHost::Hosted { endpoint, .. } if endpoint.host == self.host => {
                    format!("터미널 엔진을 {engine}로 바꿨어요.")
                }
                PolicyHost::Hosted { endpoint, .. } => format!(
                    "⚠ {engine} 세션을 열지 못했어요. 다음 글은 {}에서 이어 가요.",
                    endpoint.host.label()
                ),
                _ => format!("⚠ {engine} 세션을 열지 못했어요."),
            },
        )
    }
}

fn told(running: &CoreExecution, provider: &ProviderKind) -> Result<Option<String>, String> {
    let HostResumeObservation::Available(told) =
        running.host().observe_resume_command(running.session())
    else {
        return Ok(None);
    };
    let mut words = told.argv.iter().map(String::as_str);
    let id = match provider {
        ProviderKind::Codex => words.find(|word| *word == "resume").and(words.next()),
        _ => words
            .find_map(|word| match word {
                "--resume" | "-r" | "--conversation" => Some(None),
                _ => word.strip_prefix("--resume=").map(Some),
            })
            .and_then(|joined| joined.or_else(|| words.next())),
    };
    let id = id.filter(|id| !id.is_empty() && !id.starts_with('-'));
    let id = id.ok_or("실행 중인 세션이 알려 준 재개 명령을 읽을 수 없어요")?;
    Ok(Some(id.to_owned()))
}

#[cfg(test)]
mod tests;
