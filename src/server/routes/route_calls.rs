use axum::extract::{MatchedPath, Request};
use dashmap::DashMap;
use std::sync::LazyLock;

static CALLS: LazyLock<DashMap<String, u64>> = LazyLock::new(DashMap::new);

pub(super) async fn count(request: Request) -> Request {
    if let Some(route) = request.extensions().get::<MatchedPath>() {
        let path = route.as_str();
        if let Some(mut count) = CALLS.get_mut(path) {
            *count += 1;
        } else {
            *CALLS.entry(path.to_owned()).or_default() += 1;
        }
    }
    request
}

pub(super) fn snapshot() -> serde_json::Value {
    serde_json::Value::Object(
        CALLS
            .iter()
            .map(|entry| (entry.key().clone(), (*entry.value()).into()))
            .collect(),
    )
}
