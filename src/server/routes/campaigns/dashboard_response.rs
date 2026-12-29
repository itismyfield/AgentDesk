use crate::db::campaigns::Campaign;

dashboard_response!(pub(crate) CampaignWriteResponse { pub(super) campaign: Campaign });

dashboard_response!(pub(crate) CampaignDeleteResponse {
    pub(super) deleted: String,
    pub(super) deleted_revisions: u64,
});
