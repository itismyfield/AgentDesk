use super::*;

pub(super) const SOURCE: &str = "recovered_catch_up_hourglass";

pub fn recovered_reaction_cleanup(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::Http>,
    msg: &serenity::Message,
) -> Option<impl std::future::Future<Output = ()> + Send + use<>> {
    let mine = |emoji| {
        msg.reactions.iter().any(|reaction| {
            reaction.me
                && matches!(&reaction.reaction_type, serenity::ReactionType::Unicode(name)
            if name.trim_end_matches('\u{fe0f}').chars().eq([emoji]))
        })
    };
    let observed: Vec<_> = TURN_VIEW_REACTIONS
        .into_iter()
        .filter(|&emoji| !FINAL_INTAKE_REACTIONS.contains(&emoji) && mine(emoji))
        .collect();
    if observed.is_empty() {
        return None;
    }
    let (shared, http) = (shared.clone(), http.clone());
    let target = TurnViewTarget::intake_user_message(msg.channel_id, msg.id);
    Some(async move {
        shared
            .turn_view_reconciler
            .clear_recovered_marks(&shared, http, target, &observed)
            .await;
    })
}

impl TurnViewReconciler {
    async fn clear_recovered_marks(
        &self,
        shared: &SharedData,
        http: Arc<serenity::Http>,
        target: TurnViewTarget,
        observed: &[char],
    ) {
        let generation = shared.restart.current_generation;
        let Some(identity) = self.resolve_identity(
            shared,
            target.kind,
            TurnViewIdentity::IntakeHttp(http),
            SOURCE,
        ) else {
            return;
        };
        let current = || {
            self.current_view(shared, target, SOURCE).filter(|v| {
                v.identity
                    .token_hash
                    .as_deref()
                    .is_none_or(|hash| hash == shared.token_hash)
            })
        };
        let wants = async |emoji| {
            #[cfg(unix)]
            if emoji == '⏳' {
                use crate::services::turn_orchestrator::queued_head::v2::actor::InputLocation;
                let location = match shared.mailbox_peek(target.channel_id) {
                    Some(mailbox) => mailbox.v2_input_location(target.message_id.get()).await,
                    None => Ok(InputLocation::Unobserved),
                };
                match location {
                    Ok(InputLocation::Held) | Err(_) => return true,
                    Ok(InputLocation::Unobserved)
                        if current().is_some_and(|view| view.early_accept) =>
                    {
                        return true;
                    }
                    _ => {}
                }
            }
            if let Some(v) = current().filter(|v| v.owner.generation >= generation) {
                return v.legacy_queue_reactions.contains(&emoji)
                    || reaction_set::for_state(v.applied).contains(&emoji);
            }
            self.recently_finalized_state(target, generation)
                .is_some_and(|s| reaction_set::for_state(s).contains(&emoji))
        };
        let mut cleared = Vec::new();
        for &emoji in observed {
            let guard = self.target_lock(target).lock_owned().await;
            if wants(emoji).await {
                continue;
            }
            drop(guard);
            let delete = self.apply_reaction(shared, target, emoji, false, &identity, SOURCE);
            if !delete.await.delivered() {
                continue;
            }
            cleared.push(emoji);
            let lock = self.target_lock(target);
            let _guard = lock.lock().await;
            if wants(emoji).await {
                self.compensate_reaction_ops(shared, target, &identity, SOURCE, &[(emoji, false)])
                    .await;
            } else if let Some(v) = current()
                && v.owner.generation < generation
                && reaction_set::for_state(v.applied)
                    .iter()
                    .chain(&v.legacy_queue_reactions)
                    .all(|e| cleared.contains(e))
            {
                self.discard_target_locked(target, SOURCE, &lock);
            }
        }
        self.prune_target_lock_if_idle(target);
    }
}
