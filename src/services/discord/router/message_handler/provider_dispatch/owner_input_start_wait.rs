use super::{
    ChannelId, ChannelMailboxHandle, Front, FrontClaim, Shared, Value, owned_busy::dead_bound,
};
use crate::services::discord::queue_io::input_owner::refusal::{Attempt, Cause, Failure, NoKey};

pub(super) async fn checked_context(
    shared: &Shared,
    (channel, http): (ChannelId, &poise::serenity_prelude::Http),
    mailbox: &ChannelMailboxHandle,
    front: &Front,
) -> Result<Option<Value>, Failure> {
    let Some(ticket) = front.0.clone() else {
        return Ok(None);
    };
    let kept = mailbox
        .v2_admission_context(front.1.clone(), ticket)
        .await
        .map_err(Failure::before_key)?;
    if let Some(context) = kept
        .as_ref()
        .filter(|context| context["origin"] == "routine")
    {
        use super::super::super::turn_context::retired_dm_target;
        let retired = retired_dm_target(context) || retired_dm_target(&context["metadata"]);
        let reason = if retired {
            Some("DM routine targets are retired".to_string())
        } else {
            routine_provider_mismatch(shared, channel, http, context).await
        };
        let Some(reason) = reason else {
            return Ok(kept);
        };
        let claim = super::claim_turn(mailbox, front.1.message_id, front)
            .await?
            .ok_or_else(|| Failure::veto(NoKey::new(Cause::FrontChanged, "front_not_granted")))?;
        mailbox
            .reject_queued_routine(
                (claim.front().clone(), claim.number()),
                context.clone(),
                reason,
            )
            .await
            .map_err(Failure::before_key)?;
        return Err(Failure::before_key(if retired {
            "routine_dm_retired"
        } else {
            "routine_provider_mismatch"
        }));
    }
    Ok(kept)
}

async fn routine_provider_mismatch(
    shared: &Shared,
    channel: ChannelId,
    http: &poise::serenity_prelude::Http,
    context: &Value,
) -> Option<String> {
    use crate::services::routines::provider_choice::{AgentProviderChannels, read_thread_parent};
    if context["origin"] != "routine"
        || context["source"] != "routine"
        || context["discord_thread_id"].as_str()?.parse::<u64>().ok()? != channel.get()
    {
        return None;
    }
    let pool = shared.pg_pool.as_ref()?;
    let agent = context["agent_id"].as_str()?;
    let parent = read_thread_parent(http, channel).await.ok()??;
    let (provider, _) = AgentProviderChannels::load(pool, agent)
        .await
        .ok()?
        .registered_parent(parent.get(), None)?;
    (provider != shared.provider).then(|| {
        format!(
            "routine thread {channel} provider mismatch: mailbox={} parent={}",
            shared.provider.as_str(),
            provider.as_str(),
        )
    })
}

pub(super) fn keyed_to_channel(origin: super::InputOrigin) -> Option<bool> {
    use super::InputOrigin::{EffortContinue, HttpStart, Routine};
    match origin {
        Routine => None,
        origin => Some(origin.is_person() || origin == HttpStart || origin == EffortContinue),
    }
}

pub(super) async fn recover_dead(
    shared: &Shared,
    channel: ChannelId,
    context: &Value,
    recovery: &super::super::start_failure::MissingRecovery,
) -> Result<(), String> {
    let origin = super::InputOrigin::from_context(Some(context));
    let provider = &shared.provider;
    let (key, verified_thread) = match keyed_to_channel(origin) {
        Some(false) => return Ok(()),
        Some(true) => (
            crate::services::discord::adk_session::turn_session_key(shared, channel, provider)
                .await,
            false,
        ),
        None => match super::super::super::headless_turn::owner_channel_start_key(
            shared, channel, context,
        )
        .await
        {
            Some((None, true)) => return Err("channel execution unavailable".into()),
            Some(target) => target,
            None => return Ok(()),
        },
    };
    let host = crate::services::turn_host::for_observation(
        shared.pg_pool.as_ref(),
        provider,
        channel.get(),
        key.as_deref(),
    )
    .await;
    if dead_bound::record(&host)
        .is_some_and(crate::services::herdr_launch::retire::recovered_missing)
    {
        recovery.mark();
    }
    let Some(alive) = dead_bound::execution_alive(&host) else {
        return Ok(());
    };
    if tokio::task::spawn_blocking(alive)
        .await
        .map_err(|e| e.to_string())?
    {
        return Ok(());
    }
    let logical = if verified_thread {
        key.as_deref()
            .and_then(crate::services::discord::session_identity::tmux_name_from_session_key)
    } else {
        super::super::super::headless_turn::owner_start_pane(shared, channel, context)
            .await
            .ok()
            .flatten()
            .map(|(logical, _)| logical)
    }
    .ok_or("channel execution unavailable")?;
    let mailbox = shared.mailbox(channel);
    let at = (provider, channel, key.as_deref(), logical.as_str());
    dead_bound::recover(
        shared,
        at,
        &host,
        &mailbox,
        dead_bound::LeaseRef::Acquire,
        || recovery.mark(),
    )
    .await
    .map_err(|e| match e {
        dead_bound::DeadBound::Refused(s)
        | dead_bound::DeadBound::Retry(s)
        | dead_bound::DeadBound::Reobserve(s) => s,
    })
}
pub(super) async fn reject(
    shared: &Shared,
    channel: ChannelId,
    (mailbox, claim): (&ChannelMailboxHandle, &FrontClaim),
    reason: String,
    recovery: super::super::start_failure::MissingRecovery,
) -> Attempt {
    use super::super::start_failure;
    tracing::info!(channel_id = channel.get(), %reason, "start refused: Bound execution unrecoverable");
    let failure = start_failure::Failure::claimed(mailbox, claim).with_recovery(recovery);
    failure
        .fail(Some(shared.clone()), channel, reason)
        .await
        .map_err(Failure::before_key)?;
    Err(Failure::before_key(start_failure::RECOVERY_REFUSED))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::db::dispatched_session_canonical_identity::{
        CanonicalSessionIdentity, SessionIdentityKind,
    };
    use crate::db::dispatched_sessions::hosted_execution::{self as rows, HostedState};
    use crate::services::discord::recovery_engine::host_reconcile::{
        HostReconcile, reconcile_hosted,
    };
    use crate::services::session_host::herdr_socket_rig_tests as herdr;
    use crate::services::session_host::{self, HerdrExecutionMatch};

    pub(crate) struct Orphan {
        channel: u64,
        nonce: String,
        owner: String,
        token: String,
        rig: herdr::HerdrRig,
        pool: sqlx::PgPool,
    }

    impl Orphan {
        pub(crate) async fn install_bound(
            shared: &Shared,
            channel: ChannelId,
            rig: herdr::HerdrRig,
        ) -> Self {
            let channel = channel.get();
            let orphan = Self {
                channel,
                nonce: format!("{channel:032x}"),
                owner: super::super::ProviderKind::Claude
                    .build_tmux_session_name(&format!("orphan-{channel}")),
                token: shared.token_hash.clone(),
                rig,
                pool: shared.pg_pool.as_ref().unwrap().clone(),
            };
            orphan.seed().await;
            orphan.mark("spawn_nonce", &orphan.nonce);
            orphan
        }

        pub(crate) fn lose_pane(&self) {
            self.rig.show_panes(&[]);
        }

        pub(crate) fn exit_provider(&self) {
            self.rig.exists(herdr::PROVIDER, false);
        }

        async fn bound_row(&self) -> rows::HostedObservation {
            let rows::HostedLookup::Found(row) = self.lookup().await else {
                panic!("lost earlier row")
            };
            assert!(matches!(row.record, rows::HostedRecord::Known(ref record)
                if record.state == HostedState::Bound && record.execution_nonce == self.nonce));
            row
        }

        pub(crate) async fn assert_bound(&self) {
            self.bound_row().await;
        }

        pub(crate) async fn bound_source_target(&self) -> serde_json::Value {
            let rows::HostedRecord::Known(record) = self.bound_row().await.record else {
                unreachable!()
            };
            serde_json::json!({"host":"herdr","owner":record.owner.logical_key,
                "root":record.owner.runtime_root,"execution_nonce":record.execution_nonce})
        }

        pub(crate) async fn execution_ended(&self) -> bool {
            crate::services::herdr_launch::retire::prove(&self.bound_row().await)
                .await
                .expect("exact earlier Herdr endpoint")
                .ended
        }

        fn mark(&self, kind: &str, value: &str) {
            let path = session_host::session_temp_path(&self.owner, kind);
            std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
            std::fs::write(path, value).unwrap();
        }

        fn hosted(&self) -> serde_json::Value {
            let mut owner = rows::test_support::owner(&self.channel.to_string());
            owner.discord_token_hash.clone_from(&self.token);
            owner.logical_key.clone_from(&self.owner);
            owner.owner_node = herdr::NODE.into();
            owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
            let mut record = rows::test_support::record(&owner, &self.nonce, HostedState::Bound);
            record.expected = Some(self.rig.expected(&self.nonce));
            record.location = Some(rows::HostedLocation {
                host: "herdr".into(),
                execution_node: herdr::NODE.into(),
                endpoint_config_key: herdr::KEY.into(),
                socket_addr: self.rig.socket().display().to_string(),
                named_session: herdr::SESSION.into(),
                pane_id: herdr::PANE.into(),
            });
            rows::test_support::wire(&record)
        }

        async fn seed(&self) {
            let hosted = self.hosted();
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash,
                     channel_id, hosted_execution, returned_hosted_execution, status)
                 VALUES ($1, 'claude', 'discord_channel', $2, $3, $4, $5, 'disconnected')
                 ON CONFLICT (session_key) DO UPDATE SET hosted_execution = EXCLUDED.hosted_execution,
                     returned_hosted_execution = EXCLUDED.returned_hosted_execution",
            )
            .bind(format!("claude/{}/test-node:{}", self.token, self.owner))
            .bind(&self.token)
            .bind(self.channel.to_string())
            .bind(&hosted)
            .bind(None::<serde_json::Value>)
            .execute(&self.pool)
            .await
            .unwrap();
            let context = self.rig.context(&self.nonce);
            self.rig.run_provider(&context, false);
            self.rig.exists(herdr::PROVIDER, true);
            self.rig.foreground(&[herdr::PROVIDER]);
            self.rig.show_panes(&[herdr::PANE]);
            self.mark("host_kind", "herdr");
            let record = serde_json::from_value(hosted).unwrap();
            let reader = session_host::SocketHerdrReader::of(&record).unwrap();
            assert_eq!(
                reconcile_hosted(&self.lookup().await, &reader),
                HostReconcile::Herdr(HerdrExecutionMatch::Match)
            );
        }

        async fn lookup(&self) -> rows::HostedLookup {
            let identity = CanonicalSessionIdentity {
                kind: SessionIdentityKind::DiscordChannel,
                discord_token_hash: &self.token,
                channel_id: &self.channel.to_string(),
            };
            let provider = "claude";
            let key = rows::HostedLookupKey::Canonical { provider, identity };
            rows::load_hosted_execution_pg(&self.pool, key).await
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn root_recovery_requires_the_exact_ended_pane_and_preserves_the_original_row_pg() {
        if !crate::services::tui_o::cutover::test_override::isolated_binding_case(concat!(
            module_path!(),
            "::root_recovery_requires_the_exact_ended_pane_and_preserves_the_original_row_pg"
        )) {
            return;
        }
        let root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let rig = herdr::HerdrRig::start();
        let registry = rig.registry_on_this_thread();
        let orphan = Orphan::install_bound(&shared, ChannelId::new(69383471), rig).await;
        let target = orphan.bound_source_target().await;
        assert!(!orphan.execution_ended().await);
        orphan.exit_provider();
        orphan.lose_pane();
        assert!(orphan.execution_ended().await);
        orphan.assert_bound().await;
        assert_eq!(orphan.bound_source_target().await, target);
        drop((orphan, registry, shared, root));
        pool.close().await;
        db.drop().await;
    }
}
