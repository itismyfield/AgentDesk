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
