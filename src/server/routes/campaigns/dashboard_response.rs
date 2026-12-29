use serde::Serialize;

use crate::db::campaigns::Campaign;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct CampaignWriteResponse {
    pub(super) campaign: Campaign,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct CampaignDeleteResponse {
    pub(super) deleted: String,
    pub(super) deleted_revisions: u64,
}
