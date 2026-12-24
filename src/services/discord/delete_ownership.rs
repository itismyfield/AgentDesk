//! Last ownership check before a common cleanup deletes a Discord message: only a proven absence
//! in every material permits the delete, and an unreadable material keeps the message.
use crate::services::provider::ProviderKind;
use crate::services::tui_o::cutover::{CleanupReach, cleanup_reach};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum OwnerSource {
    PendingStart,
    BoundNotice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum DeleteOwnership {
    ConfirmedAbsent,
    Owned(OwnerSource),
    Unreadable(OwnerSource),
}

#[derive(Clone, Copy)]
pub struct DeleteTarget<'a> {
    pub provider: &'a ProviderKind,
    pub channel_id: u64,
    pub message_id: u64,
}

pub fn delete_permitted(target: DeleteTarget<'_>, source: &str) -> bool {
    let reach = cleanup_reach(target.channel_id);
    if reach == CleanupReach::Legacy {
        return true;
    }
    let verdict = recheck(target);
    if verdict == DeleteOwnership::ConfirmedAbsent {
        return true;
    }
    observe_kept(target, reach, verdict, source);
    false
}

pub(in crate::services::discord) fn recheck(target: DeleteTarget<'_>) -> DeleteOwnership {
    use DeleteOwnership::{ConfirmedAbsent, Owned, Unreadable};
    let DeleteTarget {
        provider,
        channel_id,
        message_id,
    } = target;
    let judged = |read: Result<bool, ()>, source| match read {
        Ok(false) => ConfirmedAbsent,
        Ok(true) => Owned(source),
        Err(()) => Unreadable(source),
    };
    let pending = super::tui_direct_pending_start::holds_for_retention(
        provider,
        channel_id,
        Some(message_id),
    );
    let verdict = judged(pending.map_err(drop), OwnerSource::PendingStart);
    if verdict != ConfirmedAbsent {
        return verdict;
    }
    let notice = super::busy_followup_retry_store::notice_bound_in_channel_checked(
        provider, channel_id, message_id,
    );
    judged(notice.map_err(drop), OwnerSource::BoundNotice)
}

impl OwnerSource {
    fn outcomes(self) -> (&'static str, &'static str) {
        match self {
            Self::PendingStart => (
                "skipped_owned:pending_start",
                "skipped_unreadable:pending_start",
            ),
            Self::BoundNotice => (
                "skipped_owned:bound_notice",
                "skipped_unreadable:bound_notice",
            ),
        }
    }
}

impl DeleteOwnership {
    pub(in crate::services::discord) fn relay_delete_outcome(&self) -> &'static str {
        match self {
            Self::ConfirmedAbsent => "confirmed_absent",
            Self::Owned(source) => source.outcomes().0,
            Self::Unreadable(source) => source.outcomes().1,
        }
    }
}

/// Records a kept message; an unknown reach is named apart from a known O channel.
fn observe_kept(
    target: DeleteTarget<'_>,
    reach: CleanupReach,
    verdict: DeleteOwnership,
    source: &str,
) {
    crate::services::observability::emit_relay_delete(
        target.provider.as_str(),
        target.channel_id,
        target.message_id,
        None,
        None,
        source,
        "delete_nonterminal",
        verdict.relay_delete_outcome(),
        (reach == CleanupReach::Unknown).then_some("reach=unknown"),
    );
}

#[cfg(test)]
mod tests {
    use super::DeleteOwnership::{ConfirmedAbsent as A, Owned as O, Unreadable as U};
    use super::OwnerSource::*;
    use super::*;
    use crate::services::discord::{busy_followup_retry_store, runtime_store as rs};
    use std::path::PathBuf;

    const CH: u64 = 848_001;
    const MSG: u64 = 848_101;
    const INPUT: u64 = 848_201;

    fn write(path: Option<PathBuf>, tail: &str, bytes: &[u8]) {
        let path = path.unwrap().join(tail);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn json(value: impl serde::Serialize) -> Vec<u8> {
        serde_json::to_vec(&value).unwrap()
    }

    fn setup(case: &str) {
        let start = super::super::tui_direct_pending_start::TuiDirectPendingStart {
            provider: "claude".into(),
            channel_id: CH,
            anchor_message_id: MSG,
            ..Default::default()
        };
        let file = format!("claude_{CH}_{MSG}.json");
        match case {
            "pending start" => write(rs::tui_direct_pending_start_root(), &file, &json(start)),
            "pending start unreadable" => write(rs::tui_direct_pending_start_root(), &file, b"{"),
            "bound notice" => {
                busy_followup_retry_store::bind_notice_if_absent(
                    &ProviderKind::Claude,
                    CH,
                    INPUT,
                    MSG,
                )
                .unwrap();
            }
            "bound notice unreadable" => write(
                rs::discord_busy_followup_retries_root(),
                &format!("claude/{CH}/{INPUT}.json"),
                b"{",
            ),
            _ => {}
        }
    }

    #[test]
    fn recheck_keeps_every_owned_or_unreadable_material() {
        let provider = ProviderKind::Claude;
        let cases = [
            ("nothing", A),
            ("pending start", O(PendingStart)),
            ("pending start unreadable", U(PendingStart)),
            ("bound notice", O(BoundNotice)),
            ("bound notice unreadable", U(BoundNotice)),
        ];
        for (case, expected) in cases {
            let _root = crate::config::TestRuntimeRootGuard::new();
            setup(case);
            let target = DeleteTarget {
                provider: &provider,
                channel_id: CH,
                message_id: MSG,
            };
            let got = recheck(target);
            assert_eq!(got, expected, "{case}");
        }
    }
}
