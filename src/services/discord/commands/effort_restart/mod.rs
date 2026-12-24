mod herdr;
pub(in crate::services::discord) mod intent;
mod notice;
mod recovery;
use crate::services::tui_o::writer::physical_end as witness;

pub(in crate::services::discord) use herdr::Restart;
pub(in crate::services::discord) use herdr::notice as herdr_notice;
pub(in crate::services::discord) use recovery::{kick, resume_owed};
