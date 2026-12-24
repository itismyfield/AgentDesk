//! `/terminal`: moves a channel to another session core. Its old session ends as a restart ends
//! one, and the greeting turn opens the same conversation on the new core.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sqlx::PgPool;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep};

use super::registry::{CoreExecution, core_host};
use super::thread_host::{
    PolicyHost, begin_switch, install_choices, note_live, parent_policy, switching,
};
use super::thread_launch::host_of;
use super::{CreateSpec, HostKind, HostResumeObservation};
use crate::config::session_hosts::boot::{local_cores, local_node};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, LIVE, list_local_rows_pg, list_local_unplaced_pending_pg,
};
use crate::domain::provider::naming::build_hosted_session_name;
use crate::services::discord::runtime_store::channel_prefs::terminals;
use crate::services::provider::ProviderKind;

/// How long the command waits for the greeting turn to settle the move.
const SETTLE_WAIT: Duration = Duration::from_secs(120);

/// Installs the saved choices at boot. A session or launch on another core than its channel would
/// choose came from a move that was not saved yet, which goes on.
pub async fn restore_choices(pool: &PgPool) -> Result<(), String> {
    if local_cores().is_empty() {
        return Ok(());
    }
    let saved = terminals(pool).await?.into_iter();
    let known = |(channel, host): (u64, String)| Some((channel, HostKind::from_persisted(&host)?));
    install_choices(saved.filter_map(known).collect());
    for (channel, host, _) in live_sessions(pool).await? {
        let elsewhere = match parent_policy(channel) {
            PolicyHost::Hosted { endpoint, .. } => endpoint.host != host,
            PolicyHost::Unconfigured => true,
            PolicyHost::Unknown(_) => false,
        };
        if elsewhere && host != HostKind::Herdr {
            begin_switch(channel, host);
        }
    }
    Ok(())
}

/// This node's live sessions and the launches that recorded none yet. Each is noted as where its
/// channel runs, so the threads among them stay there when a choice moves their parent.
async fn live_sessions(
    pool: &PgPool,
) -> Result<Vec<(u64, HostKind, Box<HostedExecution>)>, String> {
    let Some(node) = local_node() else {
        return Ok(Vec::new());
    };
    let hosts = [HostKind::Herdr, HostKind::HerdrCore, HostKind::Rex];
    let mut rows = list_local_rows_pg(pool, &node, &hosts, LIVE).await?;
    rows.extend(list_local_unplaced_pending_pg(pool, &node).await?);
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

/// An admitted move of a channel to session core `host`.
pub struct Switch {
    channel: u64,
    host: HostKind,
    begun: Arc<AtomicBool>,
}

impl Switch {
    /// Admits the move of `channel`, whose stored provider session is `conversation`, to the core
    /// `engine` names; `Err` says what speaks against it. Nothing is changed yet.
    pub async fn admit(
        (pool, provider, channel): (Option<&PgPool>, &ProviderKind, u64),
        (engine, id): (&str, &str),
        conversation: Option<String>,
    ) -> Result<Self, String> {
        if !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
            let provider = provider.as_str();
            return Err(format!("{provider} 채널은 터미널 엔진을 쓰지 않아요"));
        }
        let core = (local_cores().into_iter())
            .find(|core| core.host.label() == engine)
            .ok_or_else(|| format!("이 노드에 {engine} 소켓이 설정되어 있지 않아요"))?;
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
        let live = live_sessions(pool.ok_or("저장소를 열 수 없어요")?).await?;
        let running = (live.into_iter())
            .find(|(at, _, record)| *at == channel && record.owner.provider == provider.as_str())
            .and_then(|(_, _, record)| CoreExecution::of(&record));
        let probe = format!("probe-{id}");
        let (host, socket, engine) = (core.host, core.socket_path, engine.to_owned());
        let looked = spawn_blocking(move || {
            if let Some(kept) = conversation
                && running.is_some_and(|running| tells_another(&running, &kept))
            {
                return Err("실행 중인 세션이 저장된 것과 다른 대화를 열고 있어요".into());
            }
            let core = core_host(host, &socket)?.filter(|core| core.capabilities().create);
            let name = build_hosted_session_name(channel);
            let answer = (core.ok_or("세션을 만들 수 없는 호스트예요")?)
                .find_by_idempotency_key(&CreateSpec::lookup(&name, &probe));
            (answer.map(drop)).map_err(|why| format!("{engine}이(가) 응답하지 않아요({why:?})"))
        });
        looked.await.map_err(|error| error.to_string())??;
        Ok(Self {
            channel,
            host,
            begun: Arc::default(),
        })
    }

    /// The step a restart takes between the end of the old session and the greeting's launch.
    pub fn begin(&self) -> Box<dyn FnOnce() + Send> {
        let (channel, host, begun) = (self.channel, self.host, Arc::clone(&self.begun));
        Box::new(move || {
            begin_switch(channel, host);
            begun.store(true, Ordering::Release);
        })
    }

    /// What became of the move once the greeting turn settled it, or had the time to; `None` when
    /// the old session was kept.
    pub async fn outcome(&self) -> Option<String> {
        if !self.begun.load(Ordering::Acquire) {
            return None;
        }
        let until = Instant::now() + SETTLE_WAIT;
        while switching(self.channel) == Some(self.host) && Instant::now() < until {
            sleep(Duration::from_millis(500)).await;
        }
        let engine = self.host.label();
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

/// Whether the session itself reports resuming another conversation than `kept`.
fn tells_another(running: &CoreExecution, kept: &str) -> bool {
    matches!(running.host().observe_resume_command(running.session()),
        HostResumeObservation::Available(told)
            if !told.argv.iter().any(|word| word.contains(kept)))
}

#[cfg(test)]
#[path = "terminal_switch_tests.rs"]
mod tests;
