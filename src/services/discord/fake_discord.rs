use adk_runtime::services::discord_http;
use serde_json::Value;
use std::time::Duration;

pub(crate) async fn verify_gateway(rejected: &'static str) -> Result<(), &'static str> {
    let origin = discord_http::discord_proxy_origin()?.ok_or(rejected)?;
    let reply = discord_http::build_discord_reqwest_client()
        .get(format!("{origin}/api/v10/gateway"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .map_err(|_| rejected)?;
    if !reply.status().is_success() {
        return Err(rejected);
    }
    let data: Value = reply.json().await.map_err(|_| rejected)?;
    let gateway = discord_http::validated_gateway_url(data["url"].as_str().ok_or(rejected)?)?;
    let authority = origin.strip_prefix("http://").ok_or(rejected)?;
    if gateway != format!("ws://{authority}/gateway") {
        return Err(rejected);
    }
    Ok(())
}
