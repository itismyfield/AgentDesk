use crate::domain::human_input::native_source::{Source, Ticket};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreKeyPin {
    pub binding_seq: u64,
    pub session_id: String,
    pub transcript: PathBuf,
    pub offset: u64,
    pub file: Option<[u64; 2]>,
    pub owner_root: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingIntent {
    pub ticket: Ticket,
    pub pin: PreKeyPin,
    pub selected: Option<Source>,
}
