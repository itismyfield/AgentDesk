use crate::services::discord::SharedData;
use std::sync::Arc;

#[derive(Clone)]
pub struct UnboundRuntimeSnapshot {
    pub generation: u64,
    pub entries: Vec<(String, Arc<SharedData>)>,
}
