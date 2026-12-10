//! One credential owner per Kakao account.
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex;

use super::{KakaoClient, KakaoEnvironment, KakaoError};

pub(crate) async fn shared_client(account: &str, _: bool) -> Result<Arc<KakaoClient>, KakaoError> {
    let environment = KakaoEnvironment::from_process(Some(account))?;
    static CLIENTS: OnceLock<Mutex<HashMap<String, Arc<KakaoClient>>>> = OnceLock::new();
    let mut clients = CLIENTS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .await;
    if let Some(client) = clients.get(account) {
        return Ok(client.clone());
    }
    let client = Arc::new(KakaoClient::from_environment(environment)?);
    clients.insert(account.to_string(), client.clone());
    Ok(client)
}
