//! Exact host observation for a queued start and its held-front watch.
use super::held_watch::readiness::StartHold;
use super::{
    ChannelId, ChannelMailboxHandle, Front, FrontClaim, ProviderKind, Screen, Shared, TurnHost,
    Value, claude_handoff, owned_busy::dead_bound, start_target,
};
use crate::services::discord::queue_io::input_owner::refusal::{Attempt, Cause, Failure, NoKey};
use crate::services::routines::run_diagnostics::{AgentObservation, observe_agent_start};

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

pub(super) enum Observed {
    Legacy,
    Refused,
    Native(Screen),
    /// The dead-Bound recovery left the execution's row for a later look.
    Unrecovered {
        reason: String,
        held_reason: Option<&'static str>,
    },
    /// This owner can never recover the channel's Bound execution.
    Reject(String),
}

impl Observed {
    pub(super) fn native(self) -> Option<Screen> {
        match self {
            Self::Native(screen) => Some(screen),
            Self::Unrecovered { .. } => Some(Screen::Unknown),
            Self::Legacy | Self::Refused | Self::Reject(_) => None,
        }
    }
}

impl super::Wait {
    /// The read that holds this waiting start; it decides whether the start's delay clock runs.
    pub(super) fn cause(&self) -> Option<StartHold> {
        match self {
            Self::Event(cause) => Some(*cause),
            Self::Watch(screen, _) => Some((*screen).into()),
            Self::Go | Self::Join(_) | Self::Reject(_) => None,
        }
    }
}

pub(super) async fn note_wait(
    cause: Option<StartHold>,
    shared: &Shared,
    channel: ChannelId,
    (mailbox, front): (&ChannelMailboxHandle, &Front),
    context: Option<&Value>,
) {
    let Some(cause) = cause else { return };
    super::held_watch::readiness::start_clock(mailbox, channel.get(), front, cause).await;
    let Some(context) = context.filter(|context| context["origin"] == "routine") else {
        return;
    };
    let reason = match cause {
        StartHold::Observed(Screen::Ready) => return,
        StartHold::Observed(Screen::Blocked) => "screen_blocked",
        StartHold::Observed(Screen::Modal { .. }) => "modal",
        StartHold::Observed(Screen::ActiveTurn) => "active_turn",
        StartHold::Observed(Screen::Gone) => "pane_gone",
        StartHold::Observed(Screen::Unknown) => "readiness_unknown",
        StartHold::RecoveringRow => "restarted_herdr_row",
    };
    use super::super::super::super::turn_start::discord_turn_id;
    let turn_id = discord_turn_id(
        channel,
        poise::serenity_prelude::MessageId::new(front.1.message_id),
    );
    observe_agent_start(
        shared.pg_pool.as_ref(),
        context.get("metadata"),
        &turn_id,
        AgentObservation::Wait(reason),
    )
    .await;
}

pub(super) fn durable_hold(
    provider: &ProviderKind,
    channel: u64,
    origin: super::InputOrigin,
) -> Option<StartHold> {
    use crate::services::discord::inflight::{TurnSource, load_inflight_state_read_only_result};
    use crate::services::discord::recovery_engine::herdr_row_end::owner;
    let row = load_inflight_state_read_only_result(provider, channel);
    if owner::observes_rest(provider) {
        let current = crate::services::discord::runtime_store::process_generation();
        if let Some(hold) = owner::restarted_from_read(provider, &row, current) {
            let dedicated = hold == owner::RowHold::RestartedHerdrRow
                && *provider == ProviderKind::Codex
                && origin == super::InputOrigin::HttpStart
                && row
                    .as_ref()
                    .ok()
                    .and_then(Option::as_ref)
                    .is_some_and(|row| owner::dedicated_cleanup_owner(provider, row, current));
            return Some(if dedicated {
                StartHold::RecoveringRow
            } else {
                Screen::Unknown.into()
            });
        }
    }
    row.ok()
        .flatten()
        .filter(|row| row.turn_source != TurnSource::Managed)
        .map(|_| Screen::ActiveTurn.into())
}

pub(super) fn is_prior(hold: &StartHold) -> bool {
    matches!(
        hold,
        StartHold::RecoveringRow | StartHold::Observed(Screen::Unknown)
    )
}

pub(super) async fn checked_row(
    shared: &Shared,
    channel: ChannelId,
    origin: super::InputOrigin,
) -> Option<StartHold> {
    use crate::services::discord::receipt_settle::settle_marked_row;
    use crate::services::discord::recovery_engine::{herdr_row_end, herdr_server_replaced};

    let provider = &shared.provider;
    let id = channel.get();
    let read = || durable_hold(provider, id, origin);
    let mut hold = read();
    if hold.as_ref().is_some_and(is_prior) && settle_marked_row(shared, provider, id).await {
        hold = read();
    }
    if hold.as_ref().is_some_and(is_prior) {
        wake_after_row(shared, channel);
        herdr_server_replaced::demand(shared, id);
        herdr_row_end::request_row_end(shared, provider, channel, herdr_row_end::RowEndAsk::Input);
    }
    hold
}

pub(super) async fn before_claim(
    shared: &Shared,
    channel: ChannelId,
    origin: super::InputOrigin,
) -> super::Wait {
    let hold = if shared.provider == ProviderKind::Codex && origin == super::InputOrigin::HttpStart
    {
        checked_row(shared, channel, origin).await
    } else {
        durable_hold(&shared.provider, channel.get(), origin).map(|_| Screen::ActiveTurn.into())
    };
    hold.map_or(super::Wait::Go, super::Wait::Event)
}

/// A removal (including an archive) re-runs normal admission, regardless of which recovery
/// owner cleared the prior process's row.
fn wake_after_row(shared: &Shared, channel: ChannelId) {
    use crate::services::discord::inflight::row_removed;
    use crate::services::discord::recovery_engine::herdr_row_end::owner::holds_rest;
    let provider = &shared.provider;
    let id = channel.get();
    let Some(removed) =
        row_removed::when_channel_row_clears(provider, id, || holds_rest(provider, id))
    else {
        return;
    };
    let shared = std::sync::Arc::downgrade(shared);
    tokio::spawn(async move {
        if removed.await.is_ok()
            && let Some(shared) = shared.upgrade()
        {
            crate::services::discord::queue_io::input_owner::closed::wake_waiting_owner(
                &shared, channel,
            )
            .await;
        }
    });
}

/// Whether a start of `origin` runs under the channel's key; `None`: a routine's own context says.
/// An effort continuation resumes the channel's own session.
pub(super) fn keyed_to_channel(origin: super::InputOrigin) -> Option<bool> {
    use super::InputOrigin::{EffortContinue, HttpStart, Routine};
    match origin {
        Routine => None,
        origin => Some(origin.is_person() || origin == HttpStart || origin == EffortContinue),
    }
}

/// A Herdr start under the channel's key reads its current execution; a watch never reuses an old
/// host proof. An unclear read of a Bound execution asks the shared dead-Bound recovery.
pub(super) async fn observe(shared: &Shared, channel: ChannelId, context: &Value) -> Observed {
    use crate::services::claude_tui::host_input::busy::BusyState;
    let origin = super::InputOrigin::from_context(Some(context));
    // A start apart from the channel's key keeps its native wait and existing typed refusal order.
    let provider = &shared.provider;
    let (key, verified_thread) = match keyed_to_channel(origin) {
        Some(false) => return Observed::Legacy,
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
            Some((None, true)) => return Observed::Native(Screen::Unknown),
            Some(target) => target,
            None => return Observed::Legacy,
        },
    };
    use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
    let host = crate::services::turn_host::for_observation(
        shared.pg_pool.as_ref(),
        provider,
        channel.get(),
        key.as_deref(),
    )
    .await;
    let plan = match host {
        TurnHost::Tmux | TurnHost::Return(_) => return Observed::Legacy,
        TurnHost::Herdr(plan) => plan,
        TurnHost::Refused(crate::services::turn_host::HerdrRefusal::HostedRowUnreadable {
            ..
        }) => {
            return Observed::Native(Screen::Unknown);
        }
        TurnHost::Refused(_) => return Observed::Refused,
    };
    let bound = plan.row.as_ref().is_some_and(|row| {
        matches!(&row.record, HostedRecord::Known(record) if record.state == HostedState::Bound)
    });
    let host = TurnHost::Herdr(plan);
    let (screen, logical, held_reason) = if *provider != ProviderKind::Claude {
        use crate::services::discord::turn_presence::activity::{Activity, activity_now};
        let screen = match activity_now(shared, provider, channel).await.activity {
            Activity::Idle => Screen::Ready,
            Activity::Busy => Screen::ActiveTurn,
            Activity::Unknown => Screen::Unknown,
        };
        let alive = match screen {
            Screen::Ready | Screen::ActiveTurn if bound => execution_alive(&host).await,
            _ => true,
        };
        (live_rollout(screen, bound, alive), None, None)
    } else {
        let logical = match (bound, verified_thread) {
            (true, true) => key
                .as_deref()
                .and_then(crate::services::discord::session_identity::tmux_name_from_session_key),
            (true, false) => match start_target(shared, channel, context).await {
                Ok(Some(target)) => Some(target.tmux),
                _ => return Observed::Native(Screen::Unknown),
            },
            (false, _) => None,
        };
        // The reader judges absent/retired rows before needing a pane name.
        let named = logical.as_deref().unwrap_or("");
        let observation =
            claude_handoff::observe_busy(channel.get(), named, &host, &shared.token_hash);
        let screen = match observation.state() {
            BusyState::Idle => Screen::Ready,
            BusyState::Busy => Screen::ActiveTurn,
            BusyState::Held | BusyState::Legacy => Screen::Unknown,
        };
        (screen, logical, observation.held_reason())
    };
    // Ready or Busy is a live execution's read here (Claude's reader checks it first); anything
    // else on a Bound row may be a dead one.
    if screen != Screen::Unknown || !bound {
        return Observed::Native(screen);
    }
    let logical = match logical {
        Some(logical) => logical,
        None => match start_target(shared, channel, context).await {
            Ok(Some(target)) => target.tmux,
            _ => return Observed::Native(Screen::Unknown),
        },
    };
    let mailbox = shared.mailbox(channel);
    let at = (provider, channel, key.as_deref(), logical.as_str());
    let lease = dead_bound::LeaseRef::Acquire;
    match dead_bound::recover(shared, at, &host, &mailbox, lease, || {}).await {
        Ok(()) => Observed::Native(Screen::Ready),
        Err(dead_bound::DeadBound::Refused(reason)) => Observed::Reject(reason),
        Err(dead_bound::DeadBound::Reobserve(reason) | dead_bound::DeadBound::Retry(reason)) => {
            Observed::Unrecovered {
                reason,
                held_reason,
            }
        }
    }
}

/// A rollout's Idle or Busy reads its last turn, never that the execution still runs: on a Bound
/// row it counts only while that execution is alive.
fn live_rollout(screen: Screen, bound: bool, alive: bool) -> Screen {
    match screen {
        Screen::Ready | Screen::ActiveTurn if bound && !alive => Screen::Unknown,
        screen => screen,
    }
}

/// Whether the host's Bound execution still runs at its exact endpoint; an unread one does not.
async fn execution_alive(host: &TurnHost) -> bool {
    use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
    use crate::services::session_host::{PaneProvider, PaneReading, herdr_endpoints};

    let TurnHost::Herdr(plan) = host else {
        return false;
    };
    let Some(HostedRecord::Known(record)) = plan.row.as_ref().map(|row| &row.record) else {
        return false;
    };
    let Some(expected) = record
        .expected
        .as_ref()
        .filter(|_| record.state == HostedState::Bound)
    else {
        return false;
    };
    let Some(view) = herdr_endpoints().view(record) else {
        return false;
    };
    let expected = expected.clone();
    tokio::task::spawn_blocking(move || {
        matches!(
            view.read_execution(),
            PaneReading::Present { root, provider: PaneProvider::Execution(provider) }
                if root == expected.root && provider == expected.provider_process
        )
    })
    .await
    .unwrap_or(false)
}

/// How a start that read its channel's execution waits: Ready goes on, a refusal is settled after
/// claim, and anything else is watched by `observe` itself, so each look asks the recovery again.
/// The watch carries the read that held the start, an unrecovered execution's as `Unknown`.
pub(super) async fn wait(
    observed: Observed,
    shared: &Shared,
    channel: ChannelId,
    context: &Value,
    join: bool,
) -> super::Wait {
    let mut said = None;
    let cause = match observed {
        Observed::Native(Screen::Ready) => return super::Wait::Go,
        Observed::Native(Screen::ActiveTurn) => {
            if let Some(ready) = super::busy_source::joinable(
                shared,
                channel,
                context,
                join,
                Screen::ActiveTurn,
                None,
            )
            .await
            {
                return super::Wait::Join(ready);
            }
            Screen::ActiveTurn
        }
        Observed::Reject(reason) => return super::Wait::Reject(reason),
        Observed::Unrecovered {
            reason,
            held_reason,
        } => {
            note(channel, &reason, held_reason, &mut said);
            Screen::Unknown
        }
        Observed::Native(screen) => screen,
        Observed::Legacy | Observed::Refused => Screen::Unknown,
    };
    let (shared, context) = (shared.clone(), context.clone());
    let read = move || {
        tokio::runtime::Handle::current().block_on(async {
            let observed = observe(&shared, channel, &context).await;
            if let Observed::Unrecovered {
                reason,
                held_reason,
            } = &observed
            {
                note(channel, reason, *held_reason, &mut said);
            }
            match observed.native() {
                Some(Screen::ActiveTurn)
                    if super::busy_source::joinable(
                        &shared,
                        channel,
                        &context,
                        join,
                        Screen::ActiveTurn,
                        None,
                    )
                    .await
                    .is_some() =>
                {
                    Screen::Ready
                }
                screen => screen.unwrap_or(Screen::Ready),
            }
        })
    };
    super::Wait::Watch(cause, Box::new(read))
}

/// Changes to either waiting reason reach info; a repeated pair stays at debug.
fn note(
    channel: ChannelId,
    reason: &str,
    held_reason: Option<&'static str>,
    said: &mut Option<(String, Option<&'static str>)>,
) {
    if said.as_ref().map(|(reason, held)| (reason.as_str(), *held)) == Some((reason, held_reason)) {
        tracing::debug!(
            channel_id = channel.get(),
            reason,
            held_reason,
            "start dead-Bound recovery waits"
        );
        return;
    }
    tracing::info!(
        channel_id = channel.get(),
        reason,
        held_reason,
        "start dead-Bound recovery waits"
    );
    *said = Some((reason.to_string(), held_reason));
}

/// A claimed start whose Bound execution this owner can never recover: its originals go with a
/// `Failed` receipt and a posted (or outboxed) reason, and the start settles as a non-send.
pub(super) async fn reject(
    shared: &Shared,
    channel: ChannelId,
    (mailbox, claim): (&ChannelMailboxHandle, &FrontClaim),
    reason: String,
) -> Attempt {
    use super::super::start_failure;
    tracing::info!(channel_id = channel.get(), %reason, "start refused: Bound execution unrecoverable");
    let failure = start_failure::Failure::claimed(mailbox, claim);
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
    use crate::services::discord::turn_finalizer::native_prepare;
    use crate::services::session_host::herdr_socket_rig_tests as herdr;
    use crate::services::session_host::model::{HostPresence, HostSessionRef};
    use crate::services::session_host::test_support::InjectedPresenceGuard;
    use crate::services::session_host::{self, HerdrExecutionMatch};
    use crate::services::tui_input::human_frame::history::v2::Registry;
    use crate::services::tui_input::human_frame::history::v2::native;
    use HostPresence::Missing;
    use serde_json::json;

    pub(crate) struct Orphan {
        channel: u64,
        nonce: String,
        owner: String,
        token: String,
        history: Registry,
        records: Vec<(String, native::Ticket)>,
        rig: herdr::HerdrRig,
        pool: sqlx::PgPool,
    }

    impl Orphan {
        fn with_host(
            root: &std::path::Path,
            channel: u64,
            pool: &sqlx::PgPool,
            rig: herdr::HerdrRig,
        ) -> Self {
            let make = crate::services::discord::make_shared_data_for_tests_with_storage;
            Self {
                channel,
                nonce: format!("{channel:032x}"),
                owner: ProviderKind::Claude.build_tmux_session_name(&format!("orphan-{channel}")),
                token: make(None).token_hash.clone(),
                history: Registry::at(root.join("injected_frames.json")),
                records: Vec::new(),
                rig,
                pool: pool.clone(),
            }
        }

        pub(crate) async fn install_bound(
            shared: &Shared,
            channel: ChannelId,
            host: herdr::HerdrRig,
        ) -> (Self, InjectedPresenceGuard) {
            let root = crate::services::discord::runtime_store::runtime_root().unwrap();
            let mut orphan =
                Self::with_host(&root, channel.get(), shared.pg_pool.as_ref().unwrap(), host);
            let (token, nonce) = (shared.token_hash.clone(), orphan.nonce.clone());
            orphan.leave(&root, ("herdr", &token, &nonce));
            orphan.seed().await;
            orphan.mark("spawn_nonce", &nonce);
            let session = InjectedPresenceGuard::set(HostSessionRef::tmux(&orphan.owner), Missing);
            native_prepare::BootInputs::prepare_off_worker(root, shared.restart.current_generation)
                .await
                .unwrap()
                .restore(shared)
                .await
                .unwrap();
            assert!(!native_prepare::boot_ready(shared, channel).await);
            (orphan, session)
        }

        pub(crate) fn lose_pane(&self) {
            self.rig.show_panes(&[]);
        }

        pub(crate) fn exit_provider(&self) {
            self.rig.exists(herdr::PROVIDER, false);
        }

        pub(crate) async fn assert_bound(&self) {
            let rows::HostedLookup::Found(row) = self.lookup().await else {
                panic!("lost earlier row")
            };
            assert!(matches!(row.record, rows::HostedRecord::Known(ref stored)
                if stored.state == HostedState::Bound && stored.execution_nonce == self.nonce));
            let (ns, ticket) = &self.records[0];
            assert!(
                !self
                    .history
                    .native_settlement(ns, ticket)
                    .unwrap()
                    .cleanup_complete
            );
        }

        fn leave(&mut self, root: &std::path::Path, execution: (&str, &str, &str)) {
            self.leave_at(root, execution, (Some(1), &[Some(1)]));
        }

        fn leave_at(
            &mut self,
            root: &std::path::Path,
            (host, token, nonce): (&str, &str, &str),
            (primary, sources): (Option<u64>, &[Option<u64>]),
        ) {
            use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
            let id = self.channel * 10 + self.records.len() as u64;
            let target =
                json!({"host":host,"owner":self.owner,"root":"/orphan","execution_nonce":nonce});
            let warm = root.join(format!("warm-{id}.json"));
            let mut input = Fixture::at_target(warm, id, false, target).input;
            let at = |mut facts: serde_json::Value, generation: Option<u64>| {
                if let Some(generation) = generation {
                    facts["queued_generation"] = json!(generation);
                }
                facts
            };
            let sources: Vec<_> = (id..)
                .zip(sources)
                .map(|(id, generation)| at(json!({"message_id":id}), *generation))
                .collect();
            input["identity"] = at(json!({"primary":id,"sources":sources}), primary);
            let key = json!({"identity":input["identity"],"attempt":input["attempt"]});
            let namespace = format!("claude/{token}");
            self.history.prepare(&namespace, &input).unwrap();
            let ticket = native::Ticket {
                source: Some(self.history.source(&namespace, &key).unwrap()),
                key,
                channel_id: self.channel,
                owning_episode: None,
                extra: Default::default(),
            };
            self.history.prepare_native(&namespace, &ticket).unwrap();
            self.records.push((namespace, ticket));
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
}
