#[cfg(unix)]
use super::*;
#[cfg(unix)]
impl HeadlessTurnReservation {
    pub(in crate::services::discord) async fn start_prepared_human(
        self,
        (ctx, shared, token): (&serenity::Context, &Arc<SharedData>, &str),
        request: &crate::services::discord::queue_io::human_input::HumanInputRequest,
        metadata: Option<serde_json::Value>,
    ) -> Result<HeadlessTurnStartOutcome, HeadlessTurnStartError> {
        let name = format!("{}:{}", request.source, request.author_id);
        Box::pin(super::start_reserved_headless_turn_admitted(
            ctx,
            request.channel_id,
            &request.text,
            &name,
            UserId::new(request.author_id),
            shared,
            token,
            Some(&request.source),
            metadata,
            request.channel_name_hint.clone(),
            None,
            self,
            None,
            true,
        ))
        .await
    }
}

#[cfg(unix)]
pub(super) async fn owner_start(
    (shared, channel, reservation): (&Arc<SharedData>, ChannelId, &HeadlessTurnReservation),
    prompt: &str,
    owner: (u64, &str),
    (source, metadata): (Option<&str>, Option<&serde_json::Value>),
    (channel_hint, dm): (Option<&str>, Option<bool>),
) -> Option<Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>> {
    use crate::services::discord::queue_io::input_owner::ingress::Intake;
    use crate::services::discord::queue_io::input_owner::start::HeadlessProvenance;
    let turn_id = reservation.turn_id(channel);
    let metadata = metadata.cloned();
    let provenance = HeadlessProvenance {
        owner,
        source,
        metadata,
        channel_hint,
        dm,
    };
    let mut context = provenance.json(&turn_id);
    if reservation.preserve_prompt_whitespace {
        context["preserve_prompt_whitespace"] = true.into();
    }
    let admit = super::super::provider_dispatch::owner_admit_start;
    let intake = admit(shared, channel, (&turn_id, prompt), context).await?;
    Some(match intake {
        Intake::Accepted => Ok(HeadlessTurnStartOutcome::accepted(turn_id)),
        Intake::Pending(pending) => Err(HeadlessTurnStartError::Conflict(pending.to_string())),
        Intake::Rejected(reason) | Intake::Unpublished(reason) => {
            Err(HeadlessTurnStartError::Conflict(reason))
        }
        Intake::Refused(reason) => Err(HeadlessTurnStartError::Conflict(reason.as_str().into())),
    })
}
