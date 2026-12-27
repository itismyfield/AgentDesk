mod hosted;
pub(in crate::services::discord) mod intent;
mod notice;
mod recovery;
use crate::services::tui_o::writer::physical_end as witness;

pub(in crate::services::discord) use hosted::Restart;
pub(in crate::services::discord) use hosted::notice as hosted_notice;
pub(in crate::services::discord) use recovery::{kick, resume_owed};
