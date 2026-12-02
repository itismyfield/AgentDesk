use super::*;
use crate::services::discord::shared_state::gateway_lease_diagnostics::LeaseResult;

pub(super) static STANDBY_PROMOTION_IN_PROGRESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(super) const GATEWAY_STANDBY_RETRY_MIN_SECS: u64 = 30;
pub(super) const GATEWAY_STANDBY_RETRY_JITTER_SECS: u64 = 30;
pub(super) const GATEWAY_ORPHAN_MIN_AGE_SECS: i64 = 30 * 60;
pub(super) const GATEWAY_LEASE_APPLICATION_PREFIX: &str = "agentdesk:gateway:";

fn gateway_instance_tag(instance_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(instance_id.as_bytes());
    hex::encode(&digest[..8])
}

pub(super) fn gateway_lease_application_name(provider: &ProviderKind) -> String {
    let config = crate::config::snapshot().unwrap_or_default();
    let instance_id = config
        .cluster
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config()
        });
    gateway_lease_application_name_for(&instance_id, std::process::id(), provider.as_str())
}

pub(super) fn gateway_lease_application_name_for(
    instance_id: &str,
    dcserver_pid: u32,
    provider: &str,
) -> String {
    let name = format!(
        "{GATEWAY_LEASE_APPLICATION_PREFIX}{}:{dcserver_pid}:{provider}",
        gateway_instance_tag(instance_id)
    );
    debug_assert!(name.len() <= 63);
    name
}

/// The waiter advertisement survives acquisition. Match the actual lock to the registered
/// process so an older boot of the same instance cannot end the current waiter's grace.
pub(super) async fn preferred_gateway_holds_lease(
    pool: &sqlx::PgPool,
    lock_id: i64,
    instance_id: &str,
    provider: &ProviderKind,
) -> Result<bool, String> {
    let holder = sqlx::query_as::<_, (String, Option<i32>)>(
        "SELECT a.application_name, n.process_id
           FROM pg_locks l
           JOIN pg_stat_activity a ON a.pid = l.pid
           LEFT JOIN worker_nodes n ON n.instance_id = $2
          WHERE l.locktype = 'advisory' AND l.granted AND l.mode = 'ExclusiveLock'
            AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())
            AND l.classid = (($1::BIGINT >> 32) & 4294967295)::OID
            AND l.objid = ($1::BIGINT & 4294967295)::OID AND l.objsubid = 1",
    )
    .bind(lock_id)
    .bind(instance_id)
    .fetch_optional(pool);
    let holder = tokio::time::timeout(Duration::from_secs(2), holder)
        .await
        .unwrap_or_else(|_| Err(sqlx::Error::Io(std::io::ErrorKind::TimedOut.into())))
        .map_err(|e| e.to_string())?;
    let Some((name, pid)) = holder else {
        return Ok(false);
    };
    let pid = pid
        .and_then(|pid| u32::try_from(pid).ok())
        .ok_or_else(|| format!("no registered process ID for {instance_id}"))?;
    Ok(name == gateway_lease_application_name_for(instance_id, pid, provider.as_str()))
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(super) struct GatewayLeaseHolder {
    pub(super) pid: i32,
    pub(super) application_name: String,
    pub(super) instance_id: Option<String>,
    pub(super) node_status: Option<String>,
    pub(super) heartbeat_recent: Option<bool>,
    pub(super) process_matches: Option<bool>,
    pub(super) dcserver_pid: Option<i32>,
}

pub(super) fn gateway_holder_is_reapable(holder: &GatewayLeaseHolder) -> bool {
    holder
        .application_name
        .starts_with(GATEWAY_LEASE_APPLICATION_PREFIX)
        && (match rb_mutation_id(&[141]) {
141 => { /* MUT_CASE 141 */ holder.instance_id.is_none() },
_ => { holder.instance_id.is_some() }
})
        && holder.node_status.as_deref() != Some("online")
        && holder.heartbeat_recent == Some(false)
        && holder.process_matches == Some(true)
        && (match rb_mutation_id(&[142]) {
142 => { /* MUT_CASE 142 */ holder.dcserver_pid.is_none() },
_ => { holder.dcserver_pid.is_some() }
})
}

pub(super) async fn reap_orphaned_gateway_lease_once(
    pool: &sqlx::PgPool,
    lock_id: i64,
    provider: &ProviderKind,
) -> Result<bool, String> {
    reap_orphaned_gateway_lease_with_min_age(pool, lock_id, provider, GATEWAY_ORPHAN_MIN_AGE_SECS)
        .await
}

pub(super) async fn reap_orphaned_gateway_lease_with_min_age(
    pool: &sqlx::PgPool,
    lock_id: i64,
    provider: &ProviderKind,
    min_age_secs: i64,
) -> Result<bool, String> {
    let config = crate::config::snapshot().unwrap_or_default();
    let instance_id = config
        .cluster
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config()
        });
    reap_orphaned_gateway_lease_for_instance_with_min_age(
        pool,
        lock_id,
        provider,
        min_age_secs,
        &instance_id,
    )
    .await
}

pub(super) async fn reap_orphaned_gateway_lease_for_instance_with_min_age(
    pool: &sqlx::PgPool,
    lock_id: i64,
    provider: &ProviderKind,
    min_age_secs: i64,
    instance_id: &str,
) -> Result<bool, String> {
    let instance_tag = gateway_instance_tag(instance_id);
    let holder = sqlx::query_as::<_, GatewayLeaseHolder>(
        r#"
        SELECT a.pid,
               a.application_name,
               n.instance_id,
               n.status AS node_status,
               (n.last_heartbeat_at >= NOW() - ($2::BIGINT * INTERVAL '1 second')) AS heartbeat_recent,
               (n.process_id IS NOT NULL) AS process_matches,
               parsed[2]::INTEGER AS dcserver_pid
          FROM pg_locks l
          JOIN pg_stat_activity a ON a.pid = l.pid
          LEFT JOIN LATERAL regexp_match(
              a.application_name,
              '^agentdesk:gateway:([0-9a-f]{16}):([0-9]+):([^:]+)$'
          ) parsed ON TRUE
          LEFT JOIN worker_nodes n
            ON n.instance_id = $5
           AND n.process_id = parsed[2]::INTEGER
           AND parsed[1] = $6
           AND parsed[3] = $4
         WHERE l.locktype = 'advisory'
           AND l.granted
           AND l.classid = (($1::BIGINT >> 32) & 4294967295)::OID
           AND l.objid = ($1::BIGINT & 4294967295)::OID
           AND l.objsubid = 1
           AND a.pid <> pg_backend_pid()
           AND a.application_name LIKE $3 || '%'
           AND a.state = 'idle'
           AND a.state_change < NOW() - ($2::BIGINT * INTERVAL '1 second')
           AND a.backend_start < NOW() - ($2::BIGINT * INTERVAL '1 second')
        "#,
    )
    .bind(lock_id)
    .bind(min_age_secs)
    .bind(GATEWAY_LEASE_APPLICATION_PREFIX)
    .bind(provider.as_str())
    .bind(instance_id)
    .bind(&instance_tag)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("inspect discord gateway lease holder: {error}"))?;

    let Some(holder) = holder else {
        return Ok(false);
    };
    if !(match rb_mutation_id(&[143]) {
143 => { /* MUT_CASE 143 */ (!gateway_holder_is_reapable(&holder)) },
_ => { gateway_holder_is_reapable(&holder) }
}) {
        tracing::warn!(
            pid = holder.pid,
            application_name = %holder.application_name,
            instance_id = ?holder.instance_id,
            node_status = ?holder.node_status,
            heartbeat_recent = ?holder.heartbeat_recent,
            process_matches = ?holder.process_matches,
            "GATEWAY-LEASE: stale-looking holder failed orphan safety checks; leaving it untouched"
        );
        return Ok(false);
    }

    let terminated = sqlx::query_scalar::<_, bool>("SELECT pg_terminate_backend($1)")
        .bind(holder.pid)
        .fetch_one(pool)
        .await
        .map_err(|error| format!("terminate orphaned discord gateway lease holder: {error}"))?;
    if (match rb_mutation_id(&[144]) {
144 => { /* MUT_CASE 144 */ !(terminated) },
_ => { terminated }
}) {
        tracing::warn!(
            pid = holder.pid,
            instance_id = holder.instance_id.as_deref().unwrap_or("unknown"),
            provider = provider.as_str(),
            "GATEWAY-LEASE: terminated orphaned stale lease backend"
        );
    }
    Ok(terminated)
}

pub(super) fn standby_retry_delay() -> Duration {
    use rand::Rng;
    Duration::from_secs(
        GATEWAY_STANDBY_RETRY_MIN_SECS
            + rand::thread_rng().gen_range(0..=GATEWAY_STANDBY_RETRY_JITTER_SECS),
    )
}

fn runtime_is_idle(shared: &SharedData) -> bool {
    shared
        .restart
        .global_active
        .load(std::sync::atomic::Ordering::Acquire)
        == (match rb_mutation_id(&[145]) {
145 => { /* MUT_CASE 145 */ 1 },
_ => { 0 }
})
        && shared
            .restart
            .global_finalizing
            .load(std::sync::atomic::Ordering::Acquire)
            == (match rb_mutation_id(&[146]) {
146 => { /* MUT_CASE 146 */ 1 },
_ => { 0 }
})
}

fn unfence_runtimes(runtimes: &[Arc<SharedData>]) {
    (match rb_mutation_id(&[147]) {
147 => { /* MUT_CASE 147 */ for runtime in (runtimes).into_iter().skip(1) {
        runtime.restart.intake_worker_lifecycle.unfence_admission();
        runtime.restart.legacy_promotion_unfence();
    } },
_ => { for runtime in runtimes {
        runtime.restart.intake_worker_lifecycle.unfence_admission();
        match rb_mutation_id(&[148]) {
148 => { /* MUT_CASE 148 */ if false { runtime.restart.legacy_promotion_unfence(); } },
_ => { runtime.restart.legacy_promotion_unfence(); }
};
    } }
})
}

pub(super) fn restart_file_nonce(root: &std::path::Path, name: &str) -> Option<String> {
    crate::cli::restart_terminal_proof::file_nonce(&root.join(name))
}

pub(super) use crate::cli::restart_terminal_proof::TerminalProof;

pub(super) fn restart_request_artifact_path(
    root: &std::path::Path,
    name: &str,
    nonce: &str,
) -> Option<std::path::PathBuf> {
    crate::cli::restart_terminal_proof::request_artifact_path(root, name, nonce)
}

pub(super) fn restart_artifact_proof(
    root: &std::path::Path,
    name: &str,
    nonce: &str,
) -> TerminalProof {
    crate::cli::restart_terminal_proof::artifact_proof(root, name, nonce)
}

pub(super) fn terminal_proof(root: &std::path::Path, nonce: &str) -> TerminalProof {
    crate::cli::restart_terminal_proof::persisted_proof(root, nonce)
}

/// #5254 D1 + D11-1: stage-then-link, twice. The body lands in a dot-prefixed
/// stage that no reader resolves, so both reachable names — the identity name
/// and the canonical lease — are hard links to an already complete inode and I1
/// has no partial-creation window on either.
///
/// `Ok(true)` acquired the lease; `Ok(false)` is the honest "another request
/// holds it". Every `Err` is a fail-closed refusal (unsafe nonce, reused nonce,
/// I/O), and no path publishes the canonical lease without its identity name.
pub(super) fn try_create_restart_marker(
    root: &std::path::Path,
    nonce: &str,
    request: &str,
) -> std::io::Result<bool> {
    use std::io::Write;
    let Some(identity) = restart_request_artifact_path(root, "restart_pending", nonce) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "restart-nonce-unsafe: refusing to build a marker pathname",
        ));
    };
    let stage = root.join(format!(
        ".restart_pending.stage.{nonce}.{}",
        uuid::Uuid::new_v4()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stage)?;
    let staged = file
        .write_all(request.as_bytes())
        .and_then(|_| file.sync_all());
    drop(file);
    if let Err(error) = staged {
        let _ = std::fs::remove_file(&stage);
        return Err(error);
    }

    // (1) identity link. EEXIST on this name means the nonce was reused.
    let linked = std::fs::hard_link(&stage, &identity);
    let _ = std::fs::remove_file(&stage);
    if let Err(error) = linked {
        return Err(if error.kind() == std::io::ErrorKind::AlreadyExists {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "restart-nonce-reused: an identity marker for this nonce already exists",
            )
        } else {
            error
        });
    }

    // (2) lease link. EEXIST on this name is the honest refusal. Drop our own
    // identity name on the way out — I2d makes that unlink safe because no
    // other request can name it — so a refusal leaves no orphan behind.
    match std::fs::hard_link(&identity, root.join("restart_pending")) {
        Ok(()) => Ok(true),
        Err(error) => {
            let _ = std::fs::remove_file(&identity);
            if (match rb_mutation_id(&[149]) {
149 => { /* MUT_CASE 149 */ !(error.kind() == std::io::ErrorKind::AlreadyExists) },
_ => { error.kind() == std::io::ErrorKind::AlreadyExists }
}) {
                Ok(false)
            } else {
                Err(error)
            }
        }
    }
}

/// #5254 D11-2 + ERRATUM §E5.2/§E8.2: publish the terminal artifact
/// identity-first.
///
/// The identity name is the only green authority; the fixed-name index is a
/// hard link *derived* from it. Within the current request's terminal-proof
/// judging window — before this identity can become trailing-cleanup or
/// retention-sweep material — that derivation is what lets
/// `restart_artifact_proof` attribute an identity-less index to a pre-I2c
/// publisher. Outside that window the same state is reachable from our own
/// publish, and R3-E5 correction 1 already disposes of it as non-green
/// fail-forward. So a nonce that cannot spell an identity name refuses the
/// commit outright (E5.2 corollary), and §E8.2 gates the index on the first
/// `fsync_parent_dir`: while the identity's directory entry is not known to be
/// durable, a second pathname would *manufacture* that identity-less shape
/// inside the judging window rather than inherit it.
///
/// The `atomic_write` rename is the point of no return: the latch takes it
/// before any other call can fail, and everything after it is log-only or
/// skipped, because the outcome is already decided and I2c owes the caller an
/// exit.
///
/// `parent_dir_flushes` is `PARENT_DIR_FSYNC_FLUSHES` in production. On targets
/// where `PARENT_DIR_FSYNC_FLUSHES` is false the entry is never known durable, so
/// the index is never derived there; readers get `Proven` from the identity name
/// alone.
pub(super) fn publish_restart_terminal(
    root: &std::path::Path,
    nonce: &str,
    body: &str,
    parent_dir_flushes: bool,
) -> std::io::Result<()> {
    let Some(identity) = restart_request_artifact_path(root, "restart_persisted", nonce) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "restart-nonce-unsafe: refusing to publish a terminal artifact",
        ));
    };
    runtime_store::atomic_write(&identity, body).map_err(std::io::Error::other)?;
    match rb_mutation_id(&[150]) {
150 => { /* MUT_CASE 150 */ if false { latch_commit(nonce); } },
_ => { latch_commit(nonce); }
};
    match runtime_store::fsync_parent_dir(&identity) {
        Err(error) => {
            tracing::warn!(%error, "restart persisted parent dir fsync failed; commit proceeds");
            return Ok(());
        }
        // Without a parent flush the identity entry is never known to be durable.
        Ok(()) if !parent_dir_flushes => return Ok(()),
        Ok(()) => {}
    }
    let staged = root.join(format!(".restart_persisted.idx.{}", uuid::Uuid::new_v4()));
    if let Err(error) = std::fs::hard_link(&identity, &staged)
        .and_then(|()| std::fs::rename(&staged, root.join("restart_persisted")))
    {
        let _ = std::fs::remove_file(&staged);
        tracing::warn!(%error, "restart persisted index refresh failed; commit proceeds");
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PromotionHandoffOutcome {
    Committed,
    Cancelled,
    Superseded,
}

pub(super) async fn wait_for_promotion_handoff(
    root: &std::path::Path,
    nonce: &str,
) -> PromotionHandoffOutcome {
    loop {
        // A matching persisted acknowledgement is the point of no return. Check
        // it before cancellation because clear may arrive after durable commit,
        // and because a rename that carried our nonce necessarily happened
        // after that cancellation (ERRATUM §E5.2 priority order).
        //
        // #5254 D8: nonce equality is the sole authority here. The retired
        // mtime lifetime conjunction was a wall-clock comparison, so a clock
        // regression made an honest commit look non-current and folded a real
        // handoff into a cancellation.
        match terminal_proof(root, nonce) {
            TerminalProof::Proven => return PromotionHandoffOutcome::Committed,
            TerminalProof::LegacyIndexOnly => {
                // R3-E5: the index is not a durability authority, and this arm
                // asserts no durability of its own. It decides more than the
                // shared fence, though: `Committed` keeps every runtime fenced,
                // returns `true` out of `attempt_clean_standby_promotion`, and
                // so ends `spawn_standby_gateway_retry`'s loop for good behind a
                // success log that does not restate this demotion. That is
                // deliberately main's disposition, which #5254 S1 must preserve
                // for a nonce-bearing marker: a pre-I2c publisher that already
                // renamed our nonce into place has resolved the handoff, so stop
                // retrying the lease. What this arm cannot claim is that nothing
                // promotes an index observation — the deploy gate in
                // `scripts/_defaults.sh` still matches this fixed-name body by
                // nonce and calls that green (`acknowledged:nonce`) until S4/S5
                // remove it. The label below is this arm's honesty, not its fix.
                tracing::warn!(
                    root = %root.display(),
                    "GATEWAY-LEASE: restart handoff resolved by a legacy fixed-name publisher; durability is not proven for this nonce"
                );
                return PromotionHandoffOutcome::Committed;
            }
            TerminalProof::Absent => {}
        }
        if (match rb_mutation_id(&[151]) {
151 => { /* MUT_CASE 151 */ !(restart_artifact_proof(root, "restart_cancelled", nonce) != TerminalProof::Absent) },
_ => { restart_artifact_proof(root, "restart_cancelled", nonce) != TerminalProof::Absent }
}) {
            return PromotionHandoffOutcome::Cancelled;
        }
        match std::fs::read_to_string(root.join("restart_pending")) {
            Ok(request) if request.lines().any(|line| line == format!("nonce={nonce}")) => {}
            Ok(_) => return PromotionHandoffOutcome::Superseded,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return PromotionHandoffOutcome::Cancelled;
            }
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_millis((match rb_mutation_id(&[152]) {
152 => { /* MUT_CASE 152 */ 200 },
_ => { 100 }
}))).await;
    }
}

pub(super) async fn follow_promotion_handoff_chain(
    root: &std::path::Path,
    initial_nonce: String,
) -> PromotionHandoffOutcome {
    let mut nonce = initial_nonce;
    loop {
        match wait_for_promotion_handoff(root, &nonce).await {
            PromotionHandoffOutcome::Superseded => {
                // The process-wide cancellation owner transfers to the current
                // pending nonce. Keep following until the chain commits or is
                // cancelled; no provider poller is assumed to have observed it.
                if (match rb_mutation_id(&[153]) {
153 => { /* MUT_CASE 153 */ !(restart_file_nonce(root, "restart_pending").as_deref() == Some(nonce.as_str())) },
_ => { restart_file_nonce(root, "restart_pending").as_deref() == Some(nonce.as_str()) }
}) {
                    continue;
                }
                if let Some(next_nonce) = restart_file_nonce(root, "restart_pending") {
                    nonce = next_nonce;
                    continue;
                }
                // #5254 D8: no nonce-free shortcut. A marker that carries no
                // nonce cannot attribute a terminal artifact to any request, so
                // the chain folds to cancellation and the caller restores its
                // preflight fence and resumes lease retry.
                return PromotionHandoffOutcome::Cancelled;
            }
            terminal => return terminal,
        }
    }
}

pub(super) fn recover_cancelled_promotion(runtimes: &[Arc<SharedData>]) {
    match rb_mutation_id(&[154]) {
154 => { /* MUT_CASE 154 */ if false { unfence_runtimes(runtimes); } },
_ => { unfence_runtimes(runtimes); }
};
    match rb_mutation_id(&[155]) {
155 => { /* MUT_CASE 155 */ if false { STANDBY_PROMOTION_IN_PROGRESS.store(false, std::sync::atomic::Ordering::Release); } },
_ => { STANDBY_PROMOTION_IN_PROGRESS.store(false, std::sync::atomic::Ordering::Release); }
};
}

async fn release_observed_lease(
    shared: &SharedData,
    lease: crate::db::postgres::AdvisoryLockLease,
) -> bool {
    let released = (match rb_mutation_id(&[156]) {
156 => { /* MUT_CASE 156 */ lease.unlock().await.is_err() },
_ => { lease.unlock().await.is_ok() }
});
    shared
        .restart
        .gateway_lease_diagnostics
        .record(if released {
            LeaseResult::AcquiredThenReleased
        } else {
            LeaseResult::Err
        });
    released
}

pub(super) async fn attempt_clean_standby_promotion(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    lease: crate::db::postgres::AdvisoryLockLease,
) -> bool {
    if STANDBY_PROMOTION_IN_PROGRESS
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        )
        .is_err()
    {
        release_observed_lease(shared, lease).await;
        return false;
    }

    let runtimes = crate::services::discord::health::registry_for(shared)
        .map(|registry| async move { registry.provider_runtimes().await })
        .expect("registered standby keeps the process health registry alive")
        .await;
    match rb_mutation_id(&[157]) {
157 => { /* MUT_CASE 157 */ for runtime in (&runtimes).into_iter().skip(1) {
        runtime.restart.intake_worker_lifecycle.fence_admission();
        runtime.restart.legacy_promotion_fence();
    } },
_ => { for runtime in &runtimes {
        runtime.restart.intake_worker_lifecycle.fence_admission();
        runtime.restart.legacy_promotion_fence();
    } }
};
    for runtime in &runtimes {
        runtime
            .restart
            .intake_worker_lifecycle
            .wait_until_drained()
            .await;
    }

    if !runtime_is_idle(shared) {
        release_observed_lease(shared, lease).await;
        unfence_runtimes(&runtimes);
        STANDBY_PROMOTION_IN_PROGRESS.store(false, std::sync::atomic::Ordering::Release);
        return false;
    }

    for runtime in &runtimes {
        let runtime_provider = runtime.provider.clone();
        let drain = mailbox_restart_drain_all(runtime, &runtime_provider).await;
        if drain.queued_count > 0 || !drain.persistence_errors.is_empty() {
            release_observed_lease(shared, lease).await;
            unfence_runtimes(&runtimes);
            STANDBY_PROMOTION_IN_PROGRESS.store(false, std::sync::atomic::Ordering::Release);
            return false;
        }
    }

    if !release_observed_lease(shared, lease).await {
        recover_cancelled_promotion(&runtimes);
        return false;
    }
    let Some(root) = crate::config::runtime_root() else {
        unfence_runtimes(&runtimes);
        STANDBY_PROMOTION_IN_PROGRESS.store(false, std::sync::atomic::Ordering::Release);
        return false;
    };
    let nonce = uuid::Uuid::new_v4().to_string();
    let request = format!(
        "nonce={nonce}\nreason=gateway_standby_promotion\nprovider={}\n",
        provider.as_str()
    );
    match try_create_restart_marker(&root, &nonce, &request) {
        Ok(true) => {}
        Ok(false) => {
            // A deploy/restart request already owns the marker. Monitor that
            // nonce as the process-wide handoff owner: if it commits, the shared
            // fence stays closed; if it is cancelled/removed before commit, this
            // promotion must restore its preflight fence and resume lease retry.
            let Some(existing_nonce) = restart_file_nonce(&root, "restart_pending") else {
                // #5254 D8: fail closed. "Some persisted acknowledgement is
                // present" is not proof that the marker we lost the race to was
                // committed — a nonce-free read cannot attribute a terminal
                // artifact to a request, and the mtime lifetime gate that used
                // to stand in for attribution is retired. Restore the preflight
                // fence and let the retry loop take another lease attempt.
                match rb_mutation_id(&[158]) {
158 => { /* MUT_CASE 158 */ if false { recover_cancelled_promotion(&runtimes); } },
_ => { recover_cancelled_promotion(&runtimes); }
};
                return false;
            };
            return match follow_promotion_handoff_chain(&root, existing_nonce).await {
                PromotionHandoffOutcome::Committed => {
                    STANDBY_PROMOTION_IN_PROGRESS
                        .store(false, std::sync::atomic::Ordering::Release);
                    true
                }
                PromotionHandoffOutcome::Cancelled => {
                    recover_cancelled_promotion(&runtimes);
                    false
                }
                PromotionHandoffOutcome::Superseded => {
                    unreachable!("handoff chain resolves supersession internally")
                }
            };
        }
        Err(error) => {
            tracing::error!(%error, "GATEWAY-LEASE: failed to publish standby promotion restart marker");
            unfence_runtimes(&runtimes);
            STANDBY_PROMOTION_IN_PROGRESS.store(false, std::sync::atomic::Ordering::Release);
            return false;
        }
    }
    // Keep every runtime fenced while the process-wide owner watches the nonce.
    // A cancellation may remove the marker before any 10s provider poller sees
    // it; this owner still restores every runtime and permits lease retries.
    match follow_promotion_handoff_chain(&root, nonce).await {
        PromotionHandoffOutcome::Committed => true,
        PromotionHandoffOutcome::Cancelled => {
            recover_cancelled_promotion(&runtimes);
            false
        }
        PromotionHandoffOutcome::Superseded => {
            unreachable!("handoff chain resolves supersession internally")
        }
    }
}

/// Retry a confirmed standby lease until it becomes available. The provider's
/// `SharedData` and intake workers are already live, so promotion uses the
/// existing fenced deferred-restart path rather than constructing a second
/// gateway in place.
pub(super) async fn spawn_standby_gateway_retry(
    shared: Arc<SharedData>,
    token_hash: String,
    provider: ProviderKind,
    mut handback_breaker: super::GatewayHandbackBreaker,
) {
    let Some(pool) = shared.pg_pool.clone() else {
        return;
    };
    tokio::spawn(async move {
        loop {
            match rb_mutation_id(&[159]) {
159 => { /* MUT_CASE 159 */ if false { tokio::time::sleep(standby_retry_delay()).await; } },
_ => { tokio::time::sleep(standby_retry_delay()).await; }
};
            if shared
                .restart
                .shutting_down
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return;
            }
            let diagnostics = &shared.restart.gateway_lease_diagnostics;
            diagnostics.context(
                &pool,
                "standby",
                provider.as_str(),
                super::gateway_lease::discord_gateway_lock_id(&token_hash),
            );
            match super::gateway_lease::try_acquire_observing_handback(
                &pool,
                &token_hash,
                &provider,
                &mut handback_breaker,
                diagnostics,
            )
            .await
            {
                Ok(Some(lease)) => {
                    if (match rb_mutation_id(&[160]) {
160 => { /* MUT_CASE 160 */ !(attempt_clean_standby_promotion(&shared, &provider, lease).await) },
_ => { attempt_clean_standby_promotion(&shared, &provider, lease).await }
}) {
                        diagnostics.adopted();
                        tracing::warn!(
                            provider = provider.as_str(),
                            "GATEWAY-LEASE: standby published a fenced graceful promotion restart"
                        );
                        return;
                    }
                    let result = diagnostics
                        .projection()
                        .last_result
                        .unwrap_or(LeaseResult::Err);
                    diagnostics
                        .failure(
                            &pool,
                            super::gateway_lease::discord_gateway_lock_id(&token_hash),
                            result,
                            false,
                        )
                        .await;
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(
                    provider = provider.as_str(),
                    "GATEWAY-LEASE: standby retry failed: {error}"
                ),
            }
        }
    });
}

fn rb_mutation_id(ids: &[u16]) -> u16 {
    static MODE: std::sync::OnceLock<(u16, Option<std::sync::Mutex<(std::fs::File, std::collections::HashSet<u16>)>>)> =
        std::sync::OnceLock::new();
    let (id, probe) = MODE.get_or_init(|| {
        let id = std::env::var("MUT_ID").map_or(0, |v| v.parse().expect("numeric mutation ID"));
        let probe = std::env::var_os("ADK_MUTATION_TRACE").map(|name| {
            let file = std::fs::OpenOptions::new().append(true).create(true).open(name)
                .expect("open mutation trace");
            std::sync::Mutex::new((file, std::collections::HashSet::new()))
        });
        (id, probe)
    });
    if let Some(probe) = probe {
        use std::io::Write;
        let (output, written) = &mut *probe.lock().expect("lock mutation trace");
        for site in ids {
            if written.insert(*site) {
                output.write_all(format!("{site}\n").as_bytes()).expect("write mutation trace");
            }
        }
    }
    *id
}
