#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct HostedLaunchEndpoint {
    pub execution_node: String,
    pub config_key: String,
    pub socket_addr: String,
    pub session_name: String,
}
