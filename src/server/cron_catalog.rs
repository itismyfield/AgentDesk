#[derive(Debug, Clone)]
pub struct CronJobDescriptor {
    pub job_id: String,
    pub name: String,
    pub every_ms: i64,
    pub kv_label: String,
}

pub fn github_issue_sync_descriptor(interval_minutes: u64) -> Option<CronJobDescriptor> {
    (interval_minutes > 0).then(|| CronJobDescriptor {
        job_id: "github_issue_card_sync".to_string(),
        name: "GitHub issue sync".to_string(),
        every_ms: (interval_minutes as i64) * 60_000,
        kv_label: "github_sync".to_string(),
    })
}
