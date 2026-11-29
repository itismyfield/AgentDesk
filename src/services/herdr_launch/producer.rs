//! Installs, creates and projects a single Herdr execution.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::attempt_observations::{Attempt, Fact};

/// Prepares and starts one Herdr execution for `launch.owner`'s canonical row.
pub async fn launch_herdr_session(
    pool: &PgPool,
    launch: HerdrLaunch,
    prepare: impl FnOnce(&PreparedIncarnation) -> Result<HerdrLaunchCommand, String>,
    host: Arc<dyn HerdrLaunchHost>,
) -> Result<HerdrLaunchOutcome, HerdrLaunchError> {
    let launching =
        clear_epoch::Launching::for_launch(&launch.owner).map_err(HerdrLaunchError::Prepare)?;
    let endpoint = admit(launch.endpoint.as_ref())?.clone();
    let mode = host.mode(&endpoint);
    let admitted = if mode == EndpointMode::LegacyDedicated {
        Some(
            restore_off_witness(&host, &endpoint)
                .await
                .ok_or(HerdrLaunchError::Unsupported(RESTORE_RESUME_NOT_OFF))?,
        )
    } else {
        None
    };
    let owner = launch.owner;
    let takeover_ended = launch.takeover_ended;
    let fence = crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence::acquire_async(
        &owner.logical_key,
    )
    .await
    .map_err(HerdrLaunchError::Prepare)?;
    let observed = load_row(pool, &owner).await?;
    if let HostedRecord::Known(record) = &observed.record
        && let Some(location) = awaiting_evidence(record, &endpoint)
    {
        let witness = match admitted {
            Some(witness) => witness,
            None => {
                let grant = host
                    .grants()
                    .load(&endpoint, &record.execution_nonce)
                    .await
                    .map_err(HerdrLaunchError::GrantUnavailable)?
                    .ok_or_else(|| HerdrLaunchError::Prepare("pending grant missing".into()))?;
                let granted = grant
                    .witness_for(&endpoint, &record.execution_nonce)
                    .map_err(|why| HerdrLaunchError::Prepare(format!("{why:?}")))?
                    .clone();
                let endpoint = endpoint.clone();
                let current =
                    on_blocking_thread(&host, move |host| host.current_witness(&endpoint)).await;
                if current != Some(Ok(granted.clone())) {
                    return Err(HerdrLaunchError::Prepare(
                        "server_replaced: pending grant witness changed".into(),
                    ));
                }
                host.remember_grant(grant);
                granted
            }
        };
        drop(fence);
        let attempt = Attempt::new(observed.session_id(), &record.execution_nonce);
        attempt.record(pool, Fact::ReobservePlaced);
        return probe_again(pool, &owner, record, location, witness, (&host, &attempt)).await;
    }
    match &observed.record {
        HostedRecord::Legacy => {}
        HostedRecord::Known(record) if record.state == HostedState::Retired => {
            // The successor overwrites the row, so a Claude takeover keeps this end first.
            if let Ok(channel) = owner.channel_id.parse() {
                takeover_ended(channel, &record.execution_nonce, "herdr_retired");
            }
            #[cfg(unix)]
            {
                retired_hold::before_fresh(&owner, record).await?;
            }
            #[cfg(not(unix))]
            return Err(HerdrLaunchError::RetiredHold(
                "retired hold durability is unavailable on this platform".into(),
            ));
        }
        HostedRecord::Known(record) => return Err(HerdrLaunchError::Occupied(Some(record.state))),
        HostedRecord::Unknown(_) => return Err(HerdrLaunchError::Occupied(None)),
    }
    let create_permit = if mode == EndpointMode::UserDefault {
        Some(
            host.create_permit(&endpoint)
                .await
                .map_err(HerdrLaunchError::Prepare)?,
        )
    } else {
        None
    };
    let expected_native = launch.expected_native_session_id.as_deref();
    #[cfg(unix)]
    let resume_start = codex_resume::prepare(
        &owner,
        &observed,
        launch.resume,
        expected_native,
        launch.provider_root.as_deref(),
        launch.resume_start.as_ref(),
    )
    .map_err(HerdrLaunchError::Prepare)?;
    #[cfg(not(unix))]
    let resume_start = None;
    let incarnation = herdr_incarnation(
        &owner,
        launch.channel_id,
        expected_native,
        launch.resume,
        launch.provider_root,
        resume_start,
    )
    .map_err(HerdrLaunchError::Prepare)?;
    let command = prepare(&incarnation).map_err(HerdrLaunchError::Prepare)?;
    launch_command_eligible(&command.cwd, &command.command)
        .map_err(HerdrLaunchError::Ineligible)?;
    let nonce = incarnation.context.execution_nonce.clone();
    let attempt = Attempt::new(observed.session_id(), &nonce).with_target(
        incarnation.context.expected_native_session_id.as_deref(),
        incarnation.context.provider_root.as_deref(),
        &incarnation.context.launch_mode,
    );
    // Held until this call and its create worker are both done, so no resolver judges it meanwhile.
    let in_flight = unplaced::LaunchInFlight::begin(&nonce);
    let pending =
        HostedExecution::pending(owner.clone(), nonce.clone(), source_ref(&owner, &nonce));
    match install_pending_pg(pool, &observed, pending).await {
        Ok(HostedCasOutcome::Written) => attempt.record(pool, Fact::PendingInstalled),
        Ok(HostedCasOutcome::Stale) => {
            return Err(HerdrLaunchError::Pending(
                "row changed since it was read".into(),
            ));
        }
        Err(error) => return Err(HerdrLaunchError::Pending(format!("{error:?}"))),
    }
    // The new execution is held until a reconcile admits it; an earlier admission ends here.
    crate::services::tui_prompt_dedupe::install_herdr_execution(&owner.logical_key, &nonce);
    let markers = record_herdr_host_marker(&owner.logical_key).map_err(HerdrLaunchError::Marker);
    // Hooks and binding events name an execution by its spawn nonce marker, as on tmux.
    #[cfg(unix)]
    let markers = markers.and_then(|()| {
        crate::services::tmux_common::spawn_markers::stamp_spawn_markers(
            &owner.logical_key,
            Some(&incarnation),
        )
        .map_err(|error| HerdrLaunchError::Marker(error.to_string()))
    });
    let markers = match markers {
        Ok(_) => {
            runtime_marker::clear_fresh(&owner, &nonce, &fence).map_err(HerdrLaunchError::Marker)
        }
        Err(error) => Err(error),
    };
    drop(fence);
    if let Err(error) = markers {
        attempt.record(pool, Fact::BeforeCreateNotSent);
        return Err(retire_unsent(pool, &owner, &nonce, error).await);
    }
    let checked = match launching.scope().check_epoch() {
        Ok(checked) => checked,
        Err(detail) => {
            attempt.record(pool, Fact::BeforeCreateNotSent);
            return Err(
                retire_unsent(pool, &owner, &nonce, HerdrLaunchError::NotSent(detail)).await,
            );
        }
    };

    let prepared::Created {
        witness,
        created,
        sent_at,
    } = prepared::create(
        pool,
        &owner,
        &endpoint,
        command,
        &host,
        create_permit,
        (&in_flight, checked, Some(&attempt)),
    )
    .await?;
    let indeterminate = |detail: String| HerdrLaunchOutcome::Indeterminate {
        execution_nonce: nonce.clone(),
        detail,
    };
    let (pane_id, unconfirmed) = match created {
        Some(HerdrCreateOutcome::Created { pane_id }) if !pane_id.trim().is_empty() => {
            (pane_id, None)
        }
        Some(HerdrCreateOutcome::CreatedUnconfirmed { pane_id, detail })
            if !pane_id.trim().is_empty() =>
        {
            (pane_id, Some(detail))
        }
        Some(
            HerdrCreateOutcome::Created { .. } | HerdrCreateOutcome::CreatedUnconfirmed { .. },
        ) => {
            return Ok(indeterminate("create reply named no pane".into()));
        }
        Some(HerdrCreateOutcome::NotSent(detail)) => {
            let error = HerdrLaunchError::NotSent(detail);
            return Err(retire_unsent(pool, &owner, &nonce, error).await);
        }
        Some(HerdrCreateOutcome::Indeterminate(detail)) => return Ok(indeterminate(detail)),
        None => return Ok(indeterminate("create call did not return".into())),
    };
    let location = pane_location(&endpoint, pane_id);
    #[cfg(any(test, feature = "test-support"))]
    clear_epoch::test_support::before_projection(&owner);
    // The row is read again after the socket call: only this nonce's Pending takes the pane.
    let recorded = match load_row(pool, &owner).await {
        Ok(current) => {
            record_pane_location_pg(pool, &current, &owner, &nonce, location.clone()).await
        }
        Err(error) => {
            attempt.record(pool, Fact::LocationUnconfirmed);
            return Ok(indeterminate(format!("{error:?}")));
        }
    };
    if recorded != Ok(HostedCasOutcome::Written) {
        attempt.record(pool, Fact::LocationUnconfirmed);
        return Ok(indeterminate(format!(
            "pane {} not recorded: {recorded:?}",
            location.pane_id
        )));
    }
    // The pane is recorded where reconcile finds it; its unconfirmed command is never retried.
    if let Some(detail) = unconfirmed {
        return Ok(indeterminate(format!(
            "pane {}: {detail}",
            location.pane_id
        )));
    }
    let probe = EvidenceProbe {
        location: location.clone(),
        provider: owner.provider.clone(),
        execution_nonce: nonce.clone(),
        launched_at: sent_at,
        witness,
    };
    let evidence = observed_evidence(pool, &owner, probe, &host, &attempt).await;
    Ok(HerdrLaunchOutcome::Launched {
        execution_nonce: nonce,
        location,
        evidence,
    })
}

fn awaiting_evidence<'a>(
    record: &'a HostedExecution,
    endpoint: &HerdrLaunchEndpoint,
) -> Option<&'a HostedLocation> {
    let location = record.location.as_ref()?;
    let here = (&location.execution_node, &location.endpoint_config_key)
        == (&endpoint.execution_node, &endpoint.config_key)
        && (&location.socket_addr, &location.named_session)
            == (&endpoint.socket_addr, &endpoint.herdr_session);
    (record.state == HostedState::Pending && record.expected.is_none() && here).then_some(location)
}

/// Probes the recorded pane under the selected policy's exact witness. No process that started
/// before the execution's binding context existed can carry its nonce.
async fn probe_again(
    pool: &PgPool,
    owner: &HostedOwner,
    record: &HostedExecution,
    location: &HostedLocation,
    witness: ServerWitness,
    (host, attempt): (&Arc<dyn HerdrLaunchHost>, &Attempt),
) -> Result<HerdrLaunchOutcome, HerdrLaunchError> {
    let nonce = record.execution_nonce.clone();
    let context = execution_context(&owner.provider, &nonce)
        .map_err(|detail| HerdrLaunchError::Evidence(EvidenceGap::OtherNonce(detail)))?;
    let probe = EvidenceProbe {
        location: location.clone(),
        provider: owner.provider.clone(),
        execution_nonce: nonce.clone(),
        launched_at: context.created_at.into(),
        witness,
    };
    observed_evidence(pool, owner, probe, host, attempt)
        .await
        .map_err(HerdrLaunchError::Evidence)?;
    Ok(HerdrLaunchOutcome::Launched {
        execution_nonce: nonce,
        location: location.clone(),
        evidence: Ok(()),
    })
}

async fn observed_evidence(
    pool: &PgPool,
    owner: &HostedOwner,
    probe: EvidenceProbe,
    host: &Arc<dyn HerdrLaunchHost>,
    attempt: &Attempt,
) -> Result<(), EvidenceGap> {
    let evidence = record_evidence(pool, owner, probe, host).await;
    if evidence.is_err() {
        attempt.record(pool, Fact::EvidenceUnconfirmed);
    }
    evidence
}

/// Stores the probed evidence on this nonce's Pending; a stored value that differs is left
/// in place.
async fn record_evidence(
    pool: &PgPool,
    owner: &HostedOwner,
    probe: EvidenceProbe,
    host: &Arc<dyn HerdrLaunchHost>,
) -> Result<(), EvidenceGap> {
    let (nonce, location) = (probe.execution_nonce.clone(), probe.location.clone());
    let probed = on_blocking_thread(host, move |host| host.launch_evidence(&probe)).await;
    let expected =
        probed.unwrap_or_else(|| Err(EvidenceGap::ReadFailed("probe panicked".into())))?;
    let not_recorded = |detail: String| EvidenceGap::NotRecorded(detail);
    let current = load_row(pool, owner)
        .await
        .map_err(|error| not_recorded(format!("{error:?}")))?;
    match record_launch_evidence_pg(pool, &current, owner, &nonce, location, expected).await {
        Ok(HostedCasOutcome::Written) => Ok(()),
        other => Err(not_recorded(format!("{other:?}"))),
    }
}
