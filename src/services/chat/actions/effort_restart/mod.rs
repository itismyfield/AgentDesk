mod hosted;
pub mod intent;
pub mod notice;
mod recovery;
use crate::services::tui_o::writer::physical_end as witness;

pub(in crate::services::chat) use hosted::Restart;
pub(in crate::services::chat) use hosted::notice as hosted_notice;
