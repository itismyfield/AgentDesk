use super::*;
use crate::services::cluster::intake_router_hook::owner_record::output::Scope;
use adk_runtime::services::discord_http::{admitted, within};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

type Proof = Arc<tokio::sync::Mutex<Option<(Result<u64, String>, Instant)>>>;
static PREPARED: LazyLock<Mutex<HashMap<(String, String), Proof>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const PREPARED_FOR: Duration = Duration::from_secs(60);

fn key(provider: &str, http: &serenity::Http) -> (String, String) {
    let token = blake3::hash(http.token().as_bytes()).to_hex().to_string();
    (provider.to_owned(), token)
}

async fn identity(provider: &str, http: &serenity::Http) -> Result<u64, String> {
    let proof = Arc::clone(
        PREPARED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key(provider, http))
            .or_default(),
    );
    let asked = Instant::now();
    let mut proof = proof.lock().await;
    if let Some((result, at)) = &*proof
        && (*at >= asked || (result.is_ok() && at.elapsed() < PREPARED_FOR))
    {
        return result.clone();
    }
    let lookup = within(Duration::from_secs(3), admitted(http.get_current_user()));
    let result = match lookup.await {
        Some(Ok(user)) => Ok(user.id.get()),
        Some(Err(error)) => Err(format!("owner REST identity: {error}")),
        None => Err("owner REST identity timed out".to_string()),
    };
    *proof = Some((result.clone(), Instant::now()));
    result
}

pub(in crate::services::discord::runtime_bootstrap) async fn prepare(shared: &SharedData) -> bool {
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return false;
    };
    identity(shared.provider.as_str(), &http).await.is_ok()
}

pub(super) async fn open(
    host: &GatewayHost,
    channel: u64,
    permit: &OwnerPermit,
) -> Result<Arc<GatewayPort>, String> {
    let prepare = async {
        if permit.identity.provider() != host.shared.provider.as_str()
            || permit.identity.raw_channel_id() != channel.to_string()
            || permit.executor != local_id(host.configured_id.as_deref(), host.self_id_wait).await?
        {
            return Err("channel execution permit does not identify this runtime".into());
        }
        let runtime = crate::services::discord::health::resolve_intake_worker_runtime(
            &host.shared,
            ChannelId::new(channel),
        )
        .await?;
        if runtime.shared.provider != host.shared.provider {
            return Err("channel REST runtime provider changed".into());
        }
        let http = runtime.shared.serenity_http_or_token_fallback();
        http.ok_or_else(|| "channel owner Discord REST credentials unavailable".to_string())
    };
    let http = tokio::time::timeout(Duration::from_secs(5), Box::pin(prepare))
        .await
        .map_err(|_| "owner REST preparation timed out".to_string())??;
    #[cfg(test)]
    let http = host.rest.clone().unwrap_or(http);
    let bot = identity(permit.identity.provider(), &http).await?;
    let port = GatewayPort::new(http, bot).with_owner_scope(Scope {
        pool: permit.pool.clone(),
        provider: permit.identity.provider().into(),
        execution: Some((permit.executor.clone(), permit.generation)),
    });
    Ok(Arc::new(port))
}

pub(super) async fn facts(permit: &OwnerPermit) -> Result<FencedFacts, String> {
    let (hold, rows, queued_bodies) = crate::db::o_channel_activation::owner::facts(
        &permit.pool,
        permit.identity.provider(),
        permit.identity.raw_channel_id(),
        &permit.executor,
        permit.generation,
    )
    .await
    .map_err(|error| format!("channel execution fence: {error}"))?;
    Ok(FencedFacts {
        hold,
        facts: ActivationFacts {
            open_intake: rows.open_intake,
            runner_sessions: rows.foreign_sessions,
            node_override: None,
        },
        queued_bodies,
    })
}
