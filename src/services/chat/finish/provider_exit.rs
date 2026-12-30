use super::super::native_control::{Cancellation, settle_unreceived};
use super::super::{Arc, SharedData};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedObservation, HostedState,
};
use crate::domain::human_input::native_source::Ticket;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::native_owners::ChannelOwner;
use crate::services::chat::queue::{resume_intent, retained_notice};
use crate::services::chat::session_termination::{ended_as, retire_confirmed};
use crate::services::chat::session_transition::SessionTransitionLease;
use crate::services::claude::hosted_turn::{HoldRelease, release_hold};
use crate::services::codex::hosted_turn::restart_intent;
use crate::services::session_host::registry::end_left;
use crate::services::tui_o::writer::progress::TurnInfo;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, OriginalGroup,
};
use crate::services::turn_summary_line::{Outcome, quota};

pub(super) struct Exited<'a> {
    pub nonce: &'a str,
    pub turn: Option<&'a TurnInfo>,
    pub current: Option<(&'a HostedObservation, &'a HostedExecution)>,
    pub attempts: Vec<(AttemptId, Ticket)>,
}

impl Exited<'_> {
    pub async fn end(
        self,
        shared: &Arc<SharedData>,
        pool: &sqlx::PgPool,
        channel: ChannelId,
        owner: &ChannelOwner,
    ) -> Result<Vec<(AttemptId, OriginalGroup)>, String> {
        let provider = shared.provider.as_str();
        let nonce = self.nonce;
        let live = self
            .current
            .filter(|(_, record)| record.state != HostedState::Retired);
        let (hosted_event, _transition) = match (live, self.current) {
            (Some((_, record)), _) => {
                let Ok(transition) = SessionTransitionLease::try_acquire(shared.as_ref(), channel)
                else {
                    return Ok(Vec::new());
                };
                let Ok(event) = ended_as(record).await else {
                    return Ok(Vec::new());
                };
                (event, Some(transition))
            }
            (None, Some(_)) => ("row_retired", None),
            (None, None) => ("row_replaced", None),
        };
        if shared.provider == ProviderKind::Codex
            && let Some((_, record)) = live
        {
            let owed = match restart_intent::capture(channel.get(), Ok(record), nonce.to_owned()) {
                Ok((thread, _)) => {
                    resume_intent::record_hosted(shared, channel, record, thread, None).await
                }
                Err(error) => Err(error),
            };
            if let Err(error) = owed {
                tracing::warn!(channel_id = channel.get(), execution_nonce = nonce, %error, "ended Codex thread owes no resume");
            }
        }
        let state = owner.lock().await;
        let settlement = state.settlement();
        if settlement
            .clear_fence()
            .is_some_and(|clear| !clear.confirmed())
        {
            return Ok(Vec::new());
        }
        let mut ended = Vec::new();
        let mut responding = false;
        let mut notify = std::collections::HashMap::new();
        for (id, ticket) in self.attempts {
            if let Some(input) = settlement.attempt(&id)
                && !settlement.native_control_ends(&id)
                && state.native_ticket(&id).as_ref() == Some(&ticket)
            {
                let replied = match input.phase {
                    AttemptPhase::Receipted { .. } => true,
                    AttemptPhase::Keyed { .. } => false,
                    _ => continue,
                };
                let attr = input
                    .attribution
                    .as_ref()
                    .ok_or("missing exit attribution")?;
                if replied {
                    responding = true;
                    let episode = attr.owning_episode.as_ref();
                    if !attr.followers.is_empty()
                        || !super::super::native_effects::ops_episode(episode)
                    {
                        let mut info = TurnInfo::default();
                        let mut ended_at = None;
                        if live.is_some()
                            && let Some(e) = episode
                            && e.generation == shared.restart.current_generation
                        {
                            ended_at = Some(chrono::Utc::now());
                            if let Some((source, turn)) = ticket.source.as_ref().zip(self.turn)
                                && turn.offset >= source.offset
                                && turn.source == Some(super::source_id(source))
                            {
                                info = turn.clone();
                            }
                            if info.started.is_none()
                                && let Some(ctx) = e.extra.get("execution")
                                && let Some(raw) = ctx["started_at"].as_str()
                            {
                                info.started =
                                    raw.parse().ok().or_else(|| quota::legacy_started(raw));
                            }
                        }
                        notify.insert(id.clone(), (info, ended_at));
                    }
                }
                ended.push((id, attr.original_group()));
            }
        }
        if ended.is_empty() {
            return Ok(ended);
        }
        drop(state);
        let ports = shared.native_effects();
        for (id, _) in &ended {
            ports.settle_final_answer(owner, id).await;
        }
        let mut state = owner.lock().await;
        let settlement = state.settlement();
        if settlement
            .clear_fence()
            .is_some_and(|clear| !clear.confirmed())
        {
            return Ok(Vec::new());
        }
        let pending: Vec<_> = ended
            .iter()
            .map(|(id, _)| id)
            .filter(|id| {
                !settlement.native_control_ends(id)
                    && settlement
                        .attempt(id)
                        .is_some_and(|input| input.phase.unresolved())
            })
            .collect();
        if let Some((info, ended_at)) = pending.iter().find_map(|id| notify.remove(*id)) {
            let body = info.render(Outcome::Interrupted, ended_at, || None, None);
            retained_notice::provider_exit(pool, provider, channel.get(), nonce, &body).await?;
        }
        if let Some((row, record)) = live {
            end_left(record)
                .await
                .map_err(|error| format!("{error:?}"))?;
            retire_confirmed(pool, row, record)
                .await
                .map_err(|error| format!("{error:?}"))?;
        }
        for id in pending {
            settle_unreceived(&mut state, id, Some(Cancellation::Ended)).await?;
        }
        drop(state);
        let process = self
            .current
            .and_then(|(_, record)| record.expected.as_ref())
            .map(|expected| &expected.provider_process);
        let exit_code = shell_status(provider, nonce);
        tracing::info!(
            event = "hosted_provider_exit",
            channel_id = channel.get(),
            provider,
            execution_nonce = nonce,
            provider_pid = process.map(|process| process.pid),
            provider_start = process.map(|process| process.start.as_str()),
            exit_code,
            hosted_event,
            responding,
            "provider execution ended"
        );
        match release_hold(nonce) {
            HoldRelease::Released => Ok(ended),
            kept => Err(format!("ended execution input hold: {kept:?}")),
        }
    }
}

fn shell_status(provider: &str, nonce: &str) -> Option<u8> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let context =
        crate::services::tui_prompt_dedupe::binding_context::context_path(provider, nonce).ok()?;
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(context.with_extension("status"))
        .ok()?;
    let mut status = String::new();
    file.take(4).read_to_string(&mut status).ok()?;
    status
        .parse::<u8>()
        .ok()
        .filter(|code| code.to_string() == status)
}
