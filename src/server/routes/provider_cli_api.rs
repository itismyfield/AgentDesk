use axum::Json;
use serde::Serialize;

use crate::services::provider::{ProviderCatalogEntry, public_provider_catalog};

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ProviderCliStatusResponse {
    catalog: Vec<ProviderCatalogEntry>,
}

pub async fn get_provider_cli_status() -> Json<ProviderCliStatusResponse> {
    Json(ProviderCliStatusResponse {
        catalog: public_provider_catalog(),
    })
}

#[cfg(test)]
mod tests {
    use axum::{Router, body, http::Request, routing::get};
    use tower::ServiceExt;

    #[tokio::test]
    async fn provider_cli_route_still_serves_the_public_catalog() {
        let app = Router::new().route("/provider-cli", get(super::get_provider_cli_status));
        let request = Request::get("/provider-cli").body(body::Body::empty());
        let response = app.oneshot(request.unwrap()).await.unwrap();
        assert_eq!(response.status(), 200);
        let served = body::to_bytes(response.into_body(), usize::MAX);
        let catalog = include_str!("../../../tests/fixtures/provider/public_catalog.json").trim();
        assert_eq!(served.await.unwrap(), format!(r#"{{"catalog":{catalog}}}"#));
    }
}
