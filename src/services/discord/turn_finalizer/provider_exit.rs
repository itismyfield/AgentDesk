use super::super::{SharedData, native_control::cancel_attempt};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedObservation, HostedState,
};
use crate::domain::human_input::native_source::Ticket;
use crate::domain::provider::ProviderKind;
use crate::services::claude::herdr_turn::{HoldRelease, release_hold};
use crate::services::codex::herdr_turn::restart_intent;
use crate::services::discord::herdr_terminate::{ended_as, retire_confirmed};
use crate::services::discord::native_owners::ChannelOwner;
use crate::services::discord::queue_io::{resume_intent, retained_notice};
use crate::services::discord::session_transition::SessionTransitionLease;
use crate::services::tui_o::writer::host::no_debt;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, OriginalGroup,
};
use poise::serenity_prelude::ChannelId;

pub(super) struct Exited<'a> {
    pub nonce: &'a str,
    pub current: Option<(&'a HostedObservation, &'a HostedExecution)>,
    pub attempts: Vec<(AttemptId, Ticket)>,
    pub drain: bool,
}

impl Exited<'_> {
    pub async fn end(
        self,
        shared: &SharedData,
        pool: &sqlx::PgPool,
        channel: ChannelId,
        owner: &ChannelOwner,
    ) -> Result<Vec<(AttemptId, OriginalGroup)>, String> {
        let provider = shared.provider.as_str();
        let nonce = self.nonce;
        let live = self
            .current
            .filter(|(_, record)| record.state != HostedState::Retired);
        let (herdr_event, _transition) = match (live, self.current) {
            (Some((_, record)), _) => {
                let Ok(transition) = SessionTransitionLease::try_acquire(shared, channel) else {
                    return Ok(Vec::new());
                };
                let Ok(event) = ended_as(record.clone()).await else {
                    return Ok(Vec::new());
                };
                (event, Some(transition))
            }
            (None, Some(_)) => ("row_retired", None),
            (None, None) => ("row_replaced", None),
        };
        if self.drain {
            let source = self
                .attempts
                .iter()
                .find_map(|(_, ticket)| ticket.source.as_ref());
            no_debt(channel.get(), source).await?;
        }
        if shared.provider == ProviderKind::Codex
            && let Some((_, record)) = live
        {
            let owed = match restart_intent::capture(channel.get(), Ok(record), nonce.to_owned()) {
                Ok((thread, _)) => {
                    resume_intent::record_herdr(shared, channel, record, thread, None).await
                }
                Err(error) => Err(error),
            };
            if let Err(error) = owed {
                tracing::warn!(channel_id = channel.get(), execution_nonce = nonce, %error, "ended Codex thread owes no resume");
            }
        }
        let mut state = owner.lock().await;
        let settlement = state.settlement();
        if settlement
            .clear_fence()
            .is_some_and(|clear| !clear.confirmed())
        {
            return Ok(Vec::new());
        }
        let mut ended = Vec::new();
        for (id, ticket) in self.attempts {
            let Some(attempt) = settlement.attempt(&id) else {
                continue;
            };
            if !matches!(
                attempt.phase,
                AttemptPhase::Keyed { .. } | AttemptPhase::Receipted { .. }
            ) || settlement.native_control_ends(&id)
                || state.native_ticket(&id).as_ref() != Some(&ticket)
            {
                continue;
            }
            let group = attempt
                .attribution
                .as_ref()
                .ok_or("missing exit attribution")?
                .original_group();
            ended.push((id, group));
        }
        if ended.is_empty() {
            return Ok(ended);
        }
        retained_notice::provider_exit(pool, provider, channel.get(), nonce).await?;
        if let Some((row, record)) = live {
            retire_confirmed(pool, row, record)
                .await
                .map_err(|error| format!("{error:?}"))?;
        }
        for (id, _) in &ended {
            cancel_attempt(&mut state, id).await?;
        }
        let process = self
            .current
            .and_then(|(_, record)| record.expected.as_ref())
            .map(|expected| &expected.provider_process);
        let exit_code = shell_status(provider, nonce);
        tracing::info!(
            event = "herdr_provider_exit",
            channel_id = channel.get(),
            provider,
            execution_nonce = nonce,
            provider_pid = process.map(|process| process.pid),
            provider_start = process.map(|process| process.start.as_str()),
            exit_code,
            herdr_event,
            "provider execution ended during its turn"
        );
        match release_hold(nonce) {
            HoldRelease::Released => Ok(ended),
            kept => Err(format!("ended execution input hold: {kept:?}")),
        }
    }
}

pub(super) fn shell_status(provider: &str, nonce: &str) -> Option<u8> {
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
