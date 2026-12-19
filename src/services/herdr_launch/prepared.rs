//! Physical create is independent of the subsequent pane/evidence projection.
use super::*;
use crate::services::session_host::{HostCreate, host_for};

pub(super) struct Created {
    pub witness: ServerWitness,
    pub created: Option<HerdrCreateOutcome>,
    pub sent_at: SystemTime,
}

pub(super) async fn create(
    pool: &PgPool,
    (owner, kind): (&HostedOwner, SessionIdentityKind),
    endpoint: &HerdrLaunchEndpoint,
    (command, relay, placement, parent_peer): (
        HerdrLaunchCommand,
        RecordedRelay,
        HerdrPlacement,
        Option<ServerWitness>,
    ),
    host: &Arc<dyn HerdrLaunchHost>,
    create_permit: Option<crate::services::session_host::policy::permit::CreatePermit>,
    (in_flight, checked): (&Arc<unplaced::LaunchInFlight>, clear_epoch::Checked),
) -> Result<Created, HerdrLaunchError> {
    let nonce = in_flight.nonce();
    // The worker keeps the launch in flight even if this call's awaiter is dropped.
    let held = Arc::clone(in_flight);
    let (witness, created, sent_at) = if let Some(permit) = create_permit {
        let grant = permit.grant(nonce);
        if let Err(detail) = host.grants().save(grant.clone()).await {
            return Err(retire_unsent(
                pool,
                (owner, kind),
                nonce,
                HerdrLaunchError::GrantUnavailable(detail),
            )
            .await);
        }
        host.remember_grant(grant);
        let witness = permit.witness().clone();
        let request = UserDefaultCreateRequest {
            placement,
            endpoint: endpoint.clone(),
            label: owner.logical_key.clone(),
            nonce: nonce.to_owned(),
            cwd: command.cwd,
            command: command.command,
            permit,
        };
        let sent_at = SystemTime::now();
        let created = on_blocking_thread(host, move |host| {
            let _held = held;
            let permit = match checked.begin_effect() {
                Ok(permit) => permit,
                Err(detail) => return HerdrCreateOutcome::NotSent(detail),
            };
            let create = HostCreate::herdr_user_default(host, &request, &permit);
            host_for(HostKind::Herdr)
                .create(recorded(create, relay.as_ref()))
                .into_herdr()
        })
        .await;
        (witness, created, sent_at)
    } else {
        // Repeat E7 immediately before the legacy create, preserving its original ordering.
        let Some(restore_off_witness) = restore_off_witness(host, endpoint).await else {
            let error = HerdrLaunchError::NotSent(RESTORE_RESUME_NOT_OFF.into());
            return Err(retire_unsent(pool, (owner, kind), nonce, error).await);
        };
        if parent_peer.is_some_and(|peer| peer != restore_off_witness) {
            let error = HerdrLaunchError::NotSent("parent peer changed".into());
            return Err(retire_unsent(pool, (owner, kind), nonce, error).await);
        }
        let witness = restore_off_witness.clone();
        let request = HerdrCreateRequest {
            placement,
            endpoint: endpoint.clone(),
            label: owner.logical_key.clone(),
            nonce: nonce.to_owned(),
            cwd: command.cwd,
            command: command.command,
            restore_off_witness,
        };
        let sent_at = SystemTime::now();
        let created = on_blocking_thread(host, move |host| {
            let _held = held;
            let permit = match checked.begin_effect() {
                Ok(permit) => permit,
                Err(detail) => return HerdrCreateOutcome::NotSent(detail),
            };
            let create = HostCreate::herdr(host, &request, &permit);
            host_for(HostKind::Herdr)
                .create(recorded(create, relay.as_ref()))
                .into_herdr()
        })
        .await;
        (witness, created, sent_at)
    };
    Ok(Created {
        witness,
        created,
        sent_at,
    })
}

/// The create carries the relay so the host admits it against its plan.
#[cfg(unix)]
fn recorded<'a>(
    create: HostCreate<'a>,
    relay: Option<&'a Arc<crate::services::agy_acp::relay::launch::RelayLaunch>>,
) -> HostCreate<'a> {
    match relay {
        Some(relay) => create.recorded(relay),
        None => create,
    }
}

#[cfg(not(unix))]
fn recorded<'a>(
    create: HostCreate<'a>,
    relay: Option<&std::convert::Infallible>,
) -> HostCreate<'a> {
    match relay {
        Some(never) => match *never {},
        None => create,
    }
}
pub(super) fn pending(
    owner: HostedOwner,
    nonce: &str,
    relay: &super::RecordedRelay,
) -> HostedExecution {
    let source = super::source_ref(&owner, nonce);
    #[cfg(unix)]
    let source = super::SourceRef {
        initial_source: relay.as_ref().and_then(|relay| relay.cancel_source()),
        ..source
    };
    #[cfg(not(unix))]
    let _ = relay;
    HostedExecution::pending(owner, nonce.to_owned(), source)
}
