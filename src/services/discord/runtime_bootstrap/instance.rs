use std::time::Duration;

pub(super) async fn local_id(
    configured: Option<&str>,
    max_wait: Duration,
) -> Result<String, String> {
    let published = crate::services::cluster::node_registry::SELF_INSTANCE_ID.get();
    match (configured, published) {
        (Some(configured), Some(published)) if configured != published => Err(format!(
            "published instance id {published} differs from configured {configured}"
        )),
        (Some(configured), _) => Ok(configured.to_owned()),
        (None, _) => published_self_id(max_wait)
            .await
            .ok_or_else(|| "this node's instance id is not published yet".into()),
    }
}

async fn published_self_id(max_wait: Duration) -> Option<String> {
    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        if let Some(id) = crate::services::cluster::node_registry::SELF_INSTANCE_ID.get() {
            return Some(id.clone());
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
