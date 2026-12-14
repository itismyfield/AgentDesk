use super::*;
pub(in super::super) use crate::services::tui_o::writer::agy_delivery::boot_recovery::RecordedVerdict;
use crate::services::tui_o::writer::agy_delivery::boot_recovery::{self, RecordedTurn};

pub(in super::super) fn verdict(
    root: &Path,
    provider: &ProviderKind,
    row: &InflightTurnState,
) -> RecordedVerdict {
    boot_recovery::verdict(
        root,
        provider,
        RecordedTurn {
            channel_id: row.channel_id,
            turn_id: row
                .agy_recorded_output
                .then(|| row.effective_finalizer_turn_id()),
            turn_nonce: row.turn_nonce.as_deref(),
            execution_nonce: row.hosted_execution_nonce.as_deref(),
            recorded: row.agy_recorded_output,
        },
    )
}

pub(in super::super) fn keeps(
    root: &Path,
    provider: &ProviderKind,
    row: &InflightTurnState,
) -> bool {
    verdict(root, provider, row) != RecordedVerdict::Existing
}

pub(in crate::services::discord::inflight) fn mark_owed(
    path: &Path,
    provider: &ProviderKind,
    row: &InflightTurnState,
) -> Option<InflightTurnState> {
    let root = path.parent().and_then(Path::parent)?;
    if keeps(root, provider, row) {
        return None;
    }
    crate::services::discord::inflight::terminal_receipt_stamp::keep_owed_row_marked(path, row)
}

pub(in crate::services::discord) fn without_recorded(
    mut states: Vec<InflightTurnState>,
) -> Vec<InflightTurnState> {
    let Some(root) = inflight_runtime_root() else {
        return states;
    };
    states.retain(|row| {
        let provider = row.provider_kind();
        provider.is_none_or(|provider| !keeps(&root, &provider, row))
    });
    states
}

pub(super) async fn discover_before_reap(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
) -> Result<(), String> {
    let Some(root) = inflight_runtime_root() else {
        return Ok(());
    };
    boot_recovery::discover_before_reap(root, pool, provider).await
}

#[cfg(unix)]
pub async fn recover_pending(
    http: &std::sync::Arc<crate::services::discord::serenity::Http>,
    shared: &std::sync::Arc<crate::services::discord::SharedData>,
) {
    use crate::services::discord::outbound::o_writer_io::{
        ChannelLeases, GatewayPort, agy::AgyProjection,
    };
    use boot_recovery::RecoveryScope;

    let provider = &shared.provider;
    if *provider != ProviderKind::Antigravity
        || !shared
            .restart
            .reconcile_done
            .load(std::sync::atomic::Ordering::Acquire)
    {
        return;
    }
    let (Some(inflight_root), Some(root), Some(pool)) = (
        inflight_runtime_root(),
        crate::config::runtime_root(),
        shared.pg_pool.as_ref(),
    ) else {
        return;
    };
    let scope = RecoveryScope {
        inflight_root: &inflight_root,
        root: &root,
        pool,
        provider,
        token_hash: &shared.token_hash,
    };
    let connect = async {
        let Ok(Ok(bot)) =
            tokio::time::timeout(std::time::Duration::from_secs(5), http.get_current_user()).await
        else {
            return None;
        };
        Some(
            GatewayPort::new(http.clone(), bot.id.get()).with_owner_scope(
                crate::services::cluster::intake_router_hook::owner_record::output::Scope {
                    pool: pool.clone(),
                    provider: provider.as_str().to_owned(),
                },
            ),
        )
    };
    let lease = ChannelLeases::from_shared(shared.clone());
    let projection = AgyProjection(shared.clone());
    boot_recovery::recover_pending(scope, connect, &lease, &projection).await;
}

#[cfg(test)]
mod handoff_tests {
    use super::*;

    #[tokio::test]
    async fn recorded_publish_handoff_does_not_restore_legacy_before_relay_exists() {
        let root = tempfile::tempdir().unwrap();
        let provider = ProviderKind::Antigravity;
        let mut row = InflightTurnState::new(
            provider.clone(),
            42,
            None,
            31,
            55,
            0,
            "original".into(),
            None,
            None,
            None,
            None,
            0,
        );
        boot_recovery::discover_before_reap(root.path().into(), None, &provider)
            .await
            .unwrap();
        assert_eq!(
            verdict(root.path(), &provider, &row),
            RecordedVerdict::Existing
        );

        row.agy_recorded_output = true;
        row.hosted_execution_nonce = Some(uuid::Uuid::new_v4().simple().to_string());
        assert_eq!(verdict(root.path(), &provider, &row), RecordedVerdict::Hold);
        row.hosted_execution_nonce = None;
        assert_eq!(verdict(root.path(), &provider, &row), RecordedVerdict::Hold);
        assert_eq!(
            verdict(root.path(), &ProviderKind::Claude, &row),
            RecordedVerdict::Existing
        );
    }
}
