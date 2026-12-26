use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedObservation;

type Original = (u64, u64);
type ClaimedOriginal = (u64, std::rc::Rc<dyn Fn() -> Result<Original, String>>);

thread_local! {
    static CLAIMED_ORIGINAL: std::cell::RefCell<Option<ClaimedOriginal>> =
        const { std::cell::RefCell::new(None) };
}

impl HostedTurn<'_> {
    pub fn with_claimed_child_original<R>(
        channel: u64,
        read: impl Fn() -> Result<(u64, u64), String> + 'static,
        run: impl FnOnce() -> R,
    ) -> R {
        struct Restore(Option<ClaimedOriginal>);
        impl Drop for Restore {
            fn drop(&mut self) {
                CLAIMED_ORIGINAL.set(self.0.take());
            }
        }
        let _restore = Restore(CLAIMED_ORIGINAL.replace(Some((channel, std::rc::Rc::new(read)))));
        run()
    }

    pub(super) fn child_original(&self) -> Result<Option<Original>, String> {
        use crate::services::claude_tui::owner_input;
        if owner_input::key_attempted() == Some(true) {
            return Err("child input may have been sent".into());
        }
        if let Some(original) = owner_input::original_identity() {
            return Ok(Some(original));
        }
        match CLAIMED_ORIGINAL.with_borrow(Clone::clone) {
            Some((channel, read)) if channel == self.channel_id => read().map(Some),
            Some(_) => Err("child original is for another channel".into()),
            None => Ok(None),
        }
    }

    pub fn plan_child(
        &self,
        row: Option<&HostedObservation>,
        session_key: Option<&str>,
    ) -> Result<Option<crate::services::hosted_launch::ChildLaunchPlan>, String> {
        self.checked_child_plan(row, session_key, false)
    }

    fn checked_child_plan(
        &self,
        row: Option<&HostedObservation>,
        session_key: Option<&str>,
        require_unsent: bool,
    ) -> Result<Option<crate::services::hosted_launch::ChildLaunchPlan>, String> {
        use crate::services::hosted_launch::{self, ChildLaunchPlan};
        let claude = &crate::services::provider::ProviderKind::Claude;
        self.endpoint.child_for_execution(
            &self.owner,
            (claude, self.channel_id, session_key),
            row,
            |parent, read| {
                let unsent = match read {
                    Ok(Some(row))
                        if matches!(&row.record, HostedRecord::Known(record)
                        if record.state == HostedState::Retired
                            && took_no_input(record))
                            && (require_unsent
                                || !hosted_launch::o_writer_ready(
                                    self.channel_id,
                                    RuntimeHandoffKind::ClaudeTui,
                                )) =>
                    {
                        Some(unsent_predecessor(self, parent, row)?)
                    }
                    _ if require_unsent => return Err("child retirement changed".into()),
                    _ => None,
                };
                ChildLaunchPlan::issue(
                    &self.owner,
                    &self.endpoint,
                    parent,
                    read,
                    unsent,
                    crate::services::tui_o::cutover::claude_thread::launch_policy,
                    hosted_launch::o_writer_ready,
                )
            },
        )
    }
}

fn unsent_predecessor(
    turn: &HostedTurn<'_>,
    parent: u64,
    row: &HostedObservation,
) -> Result<crate::services::hosted_launch::UnsentChild, String> {
    use crate::db::dispatched_sessions::hosted_execution::resume_plan;

    let original = turn.child_original()?.ok_or("no child attempt identity")?;
    let HostedRecord::Known(record) = &row.record else {
        return Err("no child retirement".into());
    };
    if record.owner != turn.owner {
        return Err("child retirement changed".into());
    }
    not_held(&record.execution_nonce)?;
    let proof = unsent_child(record, parent)?;
    let runtime = Handle::try_current().map_err(|error| error.to_string())?;
    let still_fresh = runtime.block_on(async {
        let Some(plan) = resume_plan::load_plan_pg(turn.pool, row.session_id(), original)
            .await
            .map_err(|error| error.to_string())?
        else {
            return Ok::<_, String>(true);
        };
        let generation = resume_plan::clear_generation_pg(turn.pool, &turn.owner)
            .await
            .map_err(|error| error.to_string())?;
        Ok(plan["next_mode"] == "fresh" && plan["clear_generation"].as_i64() == Some(generation))
    })?;
    if !still_fresh {
        return Err("child resume plan changed".into());
    }
    Ok(proof)
}
