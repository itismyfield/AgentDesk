use super::*;
pub(in crate::services::chat) async fn owner_start(
    (shared, channel, reservation): (&Arc<SharedData>, ChannelId, &HeadlessTurnReservation),
    prompt: &str,
    owner: (u64, &str),
    (source, metadata): (Option<&str>, Option<&serde_json::Value>),
    (channel_hint, dm): (Option<&str>, Option<bool>),
) -> Option<Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>> {
    use crate::services::chat::queue::input_owner::ingress::Intake;
    use crate::services::chat::queue::input_owner::start::HeadlessProvenance;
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

const RESUME_REFUSED: &str = "권한 요청에 10분 동안 답이 없어 거절됐어요. 거절된 일은 다시 요청하거나 돌려서 하지 말고, 허락이 필요 없는 다른 방법으로 남은 일을 이어 가세요. 못 한 것은 답에 적으세요.";

impl SharedData {
    pub async fn resume_refused_turn(self: &Arc<Self>, channel: ChannelId) -> Result<(), String> {
        let owner = self.settings.read().await.owner_user_id;
        let owner = owner.ok_or("no owner is configured")?;
        let reservation = crate::services::chat::input::reserve_headless_turn();
        let start = owner_start(
            (self, channel, &reservation),
            RESUME_REFUSED,
            (owner, "system"),
            (Some("permission_timeout"), None),
            (None, None),
        );
        match Box::pin(start).await {
            Some(Ok(_)) => Ok(()),
            Some(Err(refused)) => Err(refused.to_string()),
            None => Err("the owner does not take this start".into()),
        }
    }
}
