const DISCORD_GATEWAY_LOCK_PREFIX: u64 = 0x0443_0000_0000_0000;
const GATEWAY_LEASE_APPLICATION_PREFIX: &str = "agentdesk:gateway:";

fn gateway_instance_tag(instance_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(instance_id.as_bytes());
    hex::encode(&digest[..8])
}

pub(super) fn discord_gateway_lock_id(token_hash: &str) -> i64 {
    let raw = token_hash.strip_prefix("discord_").unwrap_or(token_hash);
    let hex = raw
        .get(..16)
        .filter(|prefix| prefix.chars().all(|ch| ch.is_ascii_hexdigit()))
        .unwrap_or("0");
    let parsed = u64::from_str_radix(hex, 16).unwrap_or(0);
    let suffix = parsed & 0x0000_FFFF_FFFF_FFFF;
    (DISCORD_GATEWAY_LOCK_PREFIX | suffix) as i64
}

pub(super) fn gateway_lease_application_name_for(
    instance_id: &str,
    dcserver_pid: u32,
    provider: &str,
) -> String {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};

    let name = format!(
        "{GATEWAY_LEASE_APPLICATION_PREFIX}{}:{dcserver_pid}:{provider}",
        gateway_instance_tag(instance_id)
    );
    if name.len() <= 63 && name.bytes().all(|byte| matches!(byte, b' '..=b'~')) {
        return name;
    }
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(name.as_bytes()));
    format!("{GATEWAY_LEASE_APPLICATION_PREFIX}~{digest}")
}

pub(super) async fn gateway_holder_rows(
    pool: &sqlx::PgPool,
    lock_id: i64,
    expected: Option<&str>,
) -> Result<Vec<(String, Option<String>, Option<i32>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.application_name, n.instance_id, n.process_id
           FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid
           LEFT JOIN worker_nodes n ON n.instance_id = $2 OR
               ($2 IS NULL AND n.status = 'online'
                AND n.last_heartbeat_at > NOW() - make_interval(secs => $3))
          WHERE l.locktype = 'advisory' AND l.granted AND l.mode = 'ExclusiveLock'
            AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())
            AND l.classid = (($1::BIGINT >> 32) & 4294967295)::OID
            AND l.objid = ($1::BIGINT & 4294967295)::OID AND l.objsubid = 1",
    )
    .bind(lock_id)
    .bind(expected)
    .bind(
        crate::config::snapshot()
            .unwrap_or_default()
            .cluster
            .lease_ttl_secs as f64,
    )
    .fetch_all(pool)
    .await
}

pub(super) async fn registered_gateway_holder(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &str,
) -> Result<Option<String>, sqlx::Error> {
    let lock_id = discord_gateway_lock_id(token_hash);
    let mut matching = gateway_holder_rows(pool, lock_id, None)
        .await?
        .into_iter()
        .filter_map(|(application, instance, pid)| {
            let (instance, pid) = (instance?, u32::try_from(pid?).ok()?);
            (application == gateway_lease_application_name_for(&instance, pid, provider))
                .then_some(instance)
        });
    Ok(matching.next().filter(|_| matching.next().is_none()))
}
