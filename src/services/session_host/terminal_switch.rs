use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sqlx::PgPool;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep};

use super::registry::{CoreExecution, core_host, hosted_kinds};
use super::thread_host::{
    PolicyHost, begin_switch, install_choices, note_live, note_released, order, parent_policy,
    registration, switch_resume, switching,
};
use super::thread_launch::host_of;
use super::{HostKind, HostResumeObservation};
use crate::config::session_hosts::boot::{local_cores, local_node};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, HostedState, LIVE, external, list_local_rows_pg,
    list_local_unplaced_pg,
};
use crate::domain::host_observation::EffortResume;
use crate::services::discord::runtime_store::channel_prefs::{
    TerminalMove, begin_terminal_move, end_terminal_move, terminal_moves, terminals,
};
use crate::services::herdr_launch::runtime_marker::{Release, release};
use crate::services::herdr_launch::unplaced;
use crate::services::provider::ProviderKind;

const SETTLE_WAIT: Duration = Duration::from_secs(120);

pub async fn restore_choices(pool: &PgPool) -> Result<(), String> {
    let Some(node) = local_node().filter(|_| !local_cores().is_empty()) else {
        return Ok(());
    };
    let saved = terminals(pool).await?.into_iter();
    let known = |(channel, host): (u64, String)| Some((channel, HostKind::from_persisted(&host)?));
    install_choices(saved.filter_map(known).collect());
    let released = external::released_threads(pool).await;
    note_released(released.map_err(|error| error.to_string())?);
    let live = live_sessions(pool, &node).await?;
    for (channel, moved) in terminal_moves(pool).await? {
        let original = moved.resume.as_ref().and_then(|m| m.original.as_ref());
        if original.is_some_and(|at| at.node != node) {
            continue;
        }
        let host = HostKind::from_persisted(&moved.host);
        let stayed = |(at, now, _): &(u64, HostKind, _)| *at == channel && Some(*now) != host;
        if live.iter().any(stayed) && original.is_none() {
            end_terminal_move(pool, channel, None).await?;
        } else if let Some(host) = host {
            begin_switch(channel, host, moved.resume);
        }
    }
    for row in list_local_unplaced_pg(pool, &node, "retired").await? {
        if let HostedRecord::Known(record) = row.record
            && let Ok(channel) = record.owner.channel_id.parse()
            && matches!(parent_policy(channel), PolicyHost::Hosted { endpoint, .. } if endpoint.host != HostKind::Herdr)
        {
            clear_moved(&record).await;
        }
    }
    Ok(())
}

pub async fn clear_moved(record: &HostedExecution) {
    let (owner, nonce) = (&record.owner, &record.execution_nonce);
    let launch = nonce.clone();
    if record.state == HostedState::Retired
        && record.location.is_none()
        && record.expected.is_none()
        && record.launch.is_none()
        && crate::config::runtime_root().as_deref() == Some(owner.runtime_root.as_ref())
        && unplaced::valid_nonce(nonce)
        && !unplaced::launch_in_flight(nonce)
        && super::unrecorded_launch_may_run(move |seen| seen == launch, |_| true, |_| false).await
            == Some(false)
    {
        let _ = release(record, Release::Moved).await;
    }
}

async fn live_sessions(
    pool: &PgPool,
    node: &str,
) -> Result<Vec<(u64, HostKind, Box<HostedExecution>)>, String> {
    let hosts: Vec<_> = hosted_kinds().map(HostKind::as_str).collect();
    let mut rows = list_local_rows_pg(pool, node, &hosts, LIVE).await?;
    rows.extend(list_local_unplaced_pg(pool, node, "pending").await?);
    let mut live = Vec::new();
    for row in rows {
        if let HostedRecord::Known(record) = row.record
            && let Some(host) = host_of(&record)
            && let Ok(channel) = record.owner.channel_id.parse()
        {
            note_live(channel, Some(host));
            live.push((channel, host, record));
        }
    }
    Ok(live)
}

pub async fn forget_conversation(pool: &PgPool, channel: u64) -> Result<(), String> {
    let Some(host) = switching(channel).filter(|_| switch_resume(channel).is_some()) else {
        return Ok(());
    };
    let moved = TerminalMove {
        host: host.as_str().into(),
        resume: None,
    };
    begin_terminal_move(pool, channel, &moved).await?;
    if switching(channel) != Some(host) {
        return end_terminal_move(pool, channel, None).await;
    }
    begin_switch(channel, host, None);
    Ok(())
}

pub struct Switch {
    pub outcome: Arc<Outcome>,
    pool: PgPool,
    told: Option<String>,
    _order: tokio::sync::OwnedMutexGuard<()>,
}

pub struct Outcome {
    channel: u64,
    host: HostKind,
    begun: AtomicBool,
    pub waiting: AtomicBool,
}

pub struct Moving(Switch, Option<EffortResume>);

impl Moving {
    pub async fn settle(self, ended: bool) {
        let outcome = &self.0.outcome;
        let channel = outcome.channel;
        if ended {
            begin_switch(channel, outcome.host, self.1);
            outcome.begun.store(true, Ordering::Release);
            return;
        }
        let pool = &self.0.pool;
        let undone = match (switching(channel), registration(channel)) {
            (Some(host), resume @ Some(_)) => {
                let host = host.as_str().into();
                begin_terminal_move(pool, channel, &TerminalMove { host, resume }).await
            }
            _ => end_terminal_move(pool, channel, None).await,
        };
        if let Err(error) = undone {
            tracing::warn!(channel, error, "an unmade move is kept");
        }
    }
}

impl Switch {
    pub async fn admit(
        (pool, provider, channel): (Option<&PgPool>, &ProviderKind, u64),
        engine: &str,
        conversation: Option<String>,
    ) -> Result<Self, String> {
        if !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
            let provider = provider.as_str();
            return Err(format!("{provider} 채널은 터미널 엔진을 쓰지 않아요"));
        }
        let core = (local_cores().into_iter())
            .find(|core| core.host.label() == engine)
            .ok_or_else(|| format!("이 노드에 {engine} 소켓이 설정되어 있지 않아요"))?;
        let _order = order(channel).await;
        let now = match parent_policy(channel) {
            PolicyHost::Hosted { endpoint, .. } => endpoint,
            PolicyHost::Unconfigured => return Err("이 채널에는 세션 호스트가 없어요".into()),
            PolicyHost::Unknown(why) => return Err(format!("현재 호스트를 알 수 없어요({why})")),
        };
        if now.host == core.host {
            return Err(format!("이미 {engine}에서 실행해요"));
        }
        if now.execution_node != core.execution_node {
            return Err(format!("이 채널은 {}에서 실행해요", now.execution_node));
        }
        let pool = pool.ok_or("저장소를 열 수 없어요")?;
        let live = live_sessions(pool, &core.execution_node).await?;
        let running = (live.into_iter())
            .find(|(at, _, record)| *at == channel && record.owner.provider == provider.as_str())
            .and_then(|(_, _, record)| CoreExecution::of(&record));
        let (host, socket, engine) = (core.host, core.socket_path, engine.to_owned());
        let provider = provider.clone();
        let looked = spawn_blocking(move || {
            let told = running.map_or(Ok(None), |running| told(&running, &provider))?;
            if told.is_some() && conversation.is_some() && told != conversation {
                return Err("실행 중인 세션이 저장된 것과 다른 대화를 열고 있어요".into());
            }
            let core = core_host(host, &socket)?.filter(|core| core.capabilities().create);
            let answer = core.ok_or("세션을 만들 수 없는 호스트예요")?.answers();
            answer.map_err(|why| format!("{engine}이(가) 응답하지 않아요({why:?})"))?;
            Ok::<_, String>(told)
        });
        Ok(Self {
            outcome: Arc::new(Outcome {
                channel,
                host,
                begun: AtomicBool::default(),
                waiting: AtomicBool::default(),
            }),
            pool: pool.clone(),
            told: looked.await.map_err(|error| error.to_string())??,
            _order,
        })
    }

    pub async fn begin(mut self, mut resume: Option<EffortResume>) -> Result<Moving, String> {
        if let (Some(resume), Some(told)) = (&mut resume, self.told.take()) {
            resume.native_session = told;
        }
        let resume = registration(self.outcome.channel).or(resume);
        let moved = TerminalMove {
            host: self.outcome.host.as_str().into(),
            resume,
        };
        begin_terminal_move(&self.pool, self.outcome.channel, &moved).await?;
        Ok(Moving(self, moved.resume))
    }
}

impl Outcome {
    pub async fn response(&self) -> Option<String> {
        if !self.begun.load(Ordering::Acquire) {
            return None;
        }
        let engine = self.host.label();
        if !self.waiting.load(Ordering::Acquire) && switching(self.channel) == Some(self.host) {
            return Some(format!("다음 입력부터 {engine}에서 이어 가요."));
        }
        let until = Instant::now() + SETTLE_WAIT;
        while switching(self.channel) == Some(self.host) && Instant::now() < until {
            sleep(Duration::from_millis(500)).await;
        }
        if switching(self.channel).is_some() {
            return Some(format!(
                "{engine} 세션이 아직 열리지 않았어요. 다음 입력이 전환을 이어 가요."
            ));
        }
        Some(match parent_policy(self.channel) {
            PolicyHost::Hosted { endpoint, .. } if endpoint.host == self.host => {
                format!("터미널 엔진을 {engine}(으)로 바꿨어요.")
            }
            PolicyHost::Hosted { endpoint, .. } => format!(
                "⚠ {engine} 세션을 열지 못했어요. 다음 입력은 {}에서 이어 가요.",
                endpoint.host.label()
            ),
            _ => format!("⚠ {engine} 세션을 열지 못했어요."),
        })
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
                "--resume" | "-r" => Some(None),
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
