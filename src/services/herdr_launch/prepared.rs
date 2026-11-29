//! Physical create is independent of the subsequent pane/evidence projection.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::attempt_observations::{Attempt, Fact};
use crate::services::session_host::{HostCreate, host_for};

pub(super) struct Created {
    pub witness: ServerWitness,
    pub created: Option<HerdrCreateOutcome>,
    pub sent_at: SystemTime,
}

pub(super) async fn create(
    pool: &PgPool,
    owner: &HostedOwner,
    endpoint: &HerdrLaunchEndpoint,
    command: HerdrLaunchCommand,
    host: &Arc<dyn HerdrLaunchHost>,
    create_permit: Option<crate::services::session_host::policy::permit::CreatePermit>,
    (in_flight, checked, attempt): (
        &Arc<unplaced::LaunchInFlight>,
        clear_epoch::Checked,
        Option<&Attempt>,
    ),
) -> Result<Created, HerdrLaunchError> {
    let nonce = in_flight.nonce();
    // The worker keeps the launch in flight even if this call's awaiter is dropped.
    let held = Arc::clone(in_flight);
    let record = {
        let (pool, attempt) = (pool.clone(), attempt.cloned());
        move |result: HerdrCreateOutcome| {
            record_create(&pool, attempt.as_ref(), create_fact(Some(&result)));
            result
        }
    };
    let (witness, created, sent_at) = if let Some(permit) = create_permit {
        let grant = permit.grant(nonce);
        if let Err(detail) = host.grants().save(grant.clone()).await {
            record_create(pool, attempt, Fact::BeforeCreateNotSent);
            return Err(retire_unsent(
                pool,
                owner,
                nonce,
                HerdrLaunchError::GrantUnavailable(detail),
            )
            .await);
        }
        host.remember_grant(grant);
        let witness = permit.witness().clone();
        let request = UserDefaultCreateRequest {
            endpoint: endpoint.clone(),
            label: workspace_marker(&owner.logical_key, nonce),
            cwd: command.cwd,
            command: command.command,
            permit,
        };
        let sent_at = SystemTime::now();
        let created = on_blocking_thread(host, move |host| {
            let _held = held;
            record(match checked.begin_effect() {
                Ok(permit) => host_for(HostKind::Herdr)
                    .create(HostCreate::herdr_user_default(host, &request, &permit))
                    .into_herdr(),
                Err(detail) => HerdrCreateOutcome::NotSent(detail),
            })
        })
        .await;
        (witness, created, sent_at)
    } else {
        // Repeat E7 immediately before the legacy create, preserving its original ordering.
        let Some(restore_off_witness) = restore_off_witness(host, endpoint).await else {
            record_create(pool, attempt, Fact::BeforeCreateNotSent);
            let error = HerdrLaunchError::NotSent(RESTORE_RESUME_NOT_OFF.into());
            return Err(retire_unsent(pool, owner, nonce, error).await);
        };
        let witness = restore_off_witness.clone();
        let request = HerdrCreateRequest {
            endpoint: endpoint.clone(),
            label: workspace_marker(&owner.logical_key, nonce),
            cwd: command.cwd,
            command: command.command,
            restore_off_witness,
        };
        let sent_at = SystemTime::now();
        let created = on_blocking_thread(host, move |host| {
            let _held = held;
            record(match checked.begin_effect() {
                Ok(permit) => host_for(HostKind::Herdr)
                    .create(HostCreate::herdr(host, &request, &permit))
                    .into_herdr(),
                Err(detail) => HerdrCreateOutcome::NotSent(detail),
            })
        })
        .await;
        (witness, created, sent_at)
    };
    if created.is_none() {
        record_create(pool, attempt, create_fact(None));
    }
    Ok(Created {
        witness,
        created,
        sent_at,
    })
}

fn record_create(pool: &PgPool, attempt: Option<&Attempt>, fact: Fact) {
    if let Some(attempt) = attempt {
        attempt.record(pool, fact);
    }
}

fn create_fact(result: Option<&HerdrCreateOutcome>) -> Fact {
    match result {
        Some(HerdrCreateOutcome::Created { pane_id }) if !pane_id.trim().is_empty() => {
            Fact::CreateConfirmed
        }
        Some(HerdrCreateOutcome::CreatedUnconfirmed { pane_id, .. })
            if !pane_id.trim().is_empty() =>
        {
            Fact::CreateUnconfirmed
        }
        Some(HerdrCreateOutcome::NotSent(_)) => Fact::CreateNotSent,
        Some(_) => Fact::CreateIndeterminate,
        None => Fact::CreateWorkerUnobserved,
    }
}

#[cfg(test)]
mod tests;
