//! REST and first-init facts derive from the pinned channel execution permit.
use super::*;
use crate::services::cluster::intake_router_hook::owner_record::output::Scope;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

/// Bot identity each local REST client proved, keyed by provider and token fingerprint.
type Prepared = HashMap<(String, String), (u64, Instant)>;
static PREPARED: LazyLock<Mutex<Prepared>> = LazyLock::new(|| Mutex::new(HashMap::new()));
const PREPARED_FOR: Duration = Duration::from_secs(60);

fn key(provider: &str, http: &serenity::Http) -> (String, String) {
    let token = (match rb_mutation_id(&[281]) {
281 => { /* MUT_CASE 281 */ String::new() },
_ => { blake3::hash(http.token().as_bytes()).to_hex().to_string() }
});
    ((match rb_mutation_id(&[282]) {
282 => { /* MUT_CASE 282 */ String::new() },
_ => { provider.to_owned() }
}), token)
}

/// A REST client is ready only once it names its bot; a failure clears the earlier proof.
async fn identity(provider: &str, http: &serenity::Http) -> Result<u64, String> {
    let key = key(provider, http);
    if let Some((bot, at)) = PREPARED.lock().unwrap_or_else(|e| e.into_inner()).get(&key)
        && (match rb_mutation_id(&[283]) {
283 => { /* MUT_CASE 283 */ at.elapsed() > PREPARED_FOR },
_ => { at.elapsed() < PREPARED_FOR }
})
    {
        return Ok(*bot);
    }
    let result = match tokio::time::timeout(Duration::from_secs((match rb_mutation_id(&[284]) {
284 => { /* MUT_CASE 284 */ 1 },
_ => { 3 }
})), http.get_current_user()).await {
        Ok(Ok(user)) => Ok((match rb_mutation_id(&[285]) {
285 => { /* MUT_CASE 285 */ 1 },
_ => { user.id.get() }
})),
        Ok(Err(error)) => Err(format!("owner REST identity: {error}")),
        Err(_) => Err("owner REST identity timed out".to_string()),
    };
    let mut prepared = PREPARED.lock().unwrap_or_else(|e| e.into_inner());
    match &result {
        Ok(bot) => prepared.insert(key, (match rb_mutation_id(&[286]) {
286 => { /* MUT_CASE 286 */ (*bot, Instant::now() - PREPARED_FOR) },
_ => { (*bot, Instant::now()) }
})),
        Err(_) => (match rb_mutation_id(&[287]) {
287 => { /* MUT_CASE 287 */ None },
_ => { prepared.remove(&key) }
}),
    };
    result
}

/// The routing capability publishes this provider-level result; channel ports reuse it.
pub(in crate::services::discord::runtime_bootstrap) async fn prepare(shared: &SharedData) -> bool {
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return false;
    };
    (match rb_mutation_id(&[288]) {
288 => { /* MUT_CASE 288 */ identity(shared.provider.as_str(), &http).await.is_err() },
_ => { identity(shared.provider.as_str(), &http).await.is_ok() }
})
}

pub(super) async fn open(
    host: &GatewayHost,
    channel: u64,
    permit: &OwnerPermit,
) -> Result<Arc<GatewayPort>, String> {
    let prepare = async {
        if (match rb_mutation_id(&[289]) {
289 => { /* MUT_CASE 289 */ permit.identity.provider() == host.shared.provider.as_str() },
_ => { permit.identity.provider() != host.shared.provider.as_str() }
})
            || (match rb_mutation_id(&[290]) {
290 => { /* MUT_CASE 290 */ permit.identity.raw_channel_id() == channel.to_string() },
_ => { permit.identity.raw_channel_id() != channel.to_string() }
})
            || (match rb_mutation_id(&[291]) {
291 => { /* MUT_CASE 291 */ permit.executor == local_id(host.configured_id.as_deref(), host.self_id_wait).await? },
_ => { permit.executor != local_id(host.configured_id.as_deref(), host.self_id_wait).await? }
})
        {
            return Err("channel execution permit does not identify this runtime".into());
        }
        let runtime = crate::services::discord::health::resolve_intake_worker_runtime(
            &host.shared,
            (match rb_mutation_id(&[292]) {
292 => { /* MUT_CASE 292 */ ChannelId::new(channel.wrapping_add(1).max(1)) },
_ => { ChannelId::new(channel) }
}),
        )
        .await?;
        if (match rb_mutation_id(&[293]) {
293 => { /* MUT_CASE 293 */ runtime.shared.provider == host.shared.provider },
_ => { runtime.shared.provider != host.shared.provider }
}) {
            return Err("channel REST runtime provider changed".into());
        }
        let http = runtime.http;
        #[cfg(test)]
        let http = host.rest.clone().unwrap_or(http);
        let bot = identity(permit.identity.provider(), &http).await?;
        let port = GatewayPort::new(http, (match rb_mutation_id(&[294]) {
294 => { /* MUT_CASE 294 */ 1 },
_ => { bot }
})).with_owner_scope(Scope {
            pool: permit.pool.clone(),
            provider: (match rb_mutation_id(&[295]) {
295 => { /* MUT_CASE 295 */ host.shared.provider.as_str().to_owned() },
_ => { permit.identity.provider().into() }
}),
        });
        Ok(Arc::new(port))
    };
    tokio::time::timeout(Duration::from_secs((match rb_mutation_id(&[296]) {
296 => { /* MUT_CASE 296 */ 1 },
_ => { 5 }
})), Box::pin(prepare))
        .await
        .map_err(|_| "owner REST preparation timed out".to_string())?
}

pub(super) async fn facts(permit: &OwnerPermit) -> Result<FencedFacts, String> {
    let (hold, rows, queued_bodies) = (match rb_mutation_id(&[297]) {
297 => { /* MUT_CASE 297 */ crate::db::o_channel_activation::owner::facts(
        &permit.pool,
        permit.identity.provider(),
        permit.identity.raw_channel_id(),
        &permit.executor,
        permit.generation.saturating_add(1),
    ) },
_ => { crate::db::o_channel_activation::owner::facts(
        &permit.pool,
        permit.identity.provider(),
        permit.identity.raw_channel_id(),
        &permit.executor,
        permit.generation,
    ) }
})
    .await
    .map_err(|error| format!("channel execution fence: {error}"))?;
    Ok((match rb_mutation_id(&[300]) {
300 => { /* MUT_CASE 300 */ FencedFacts {
        hold,
        facts: ActivationFacts {
            open_intake: rows.open_intake,
            runner_sessions: rows.foreign_sessions,
            node_override: None,
        },
        queued_bodies: Default::default(),
    } },
_ => { FencedFacts {
        hold,
        facts: ActivationFacts {
            open_intake: (match rb_mutation_id(&[298]) {
298 => { /* MUT_CASE 298 */ 0 },
_ => { rows.open_intake }
}),
            runner_sessions: (match rb_mutation_id(&[299]) {
299 => { /* MUT_CASE 299 */ 0 },
_ => { rows.foreign_sessions }
}),
            node_override: None,
        },
        queued_bodies,
    } }
}))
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
