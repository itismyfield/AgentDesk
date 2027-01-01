pub(crate) mod identity;
pub mod source;

pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct OutboxMessage<'a> {
    pub target: &'a str,
    pub content: &'a str,
    pub bot: &'a str,
    pub source: &'a str,
    pub reason_code: Option<&'a str>,
    pub session_key: Option<&'a str>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct NoticeCard {
    pub tone: String,
    pub status: String,
    pub title: String,
    pub project: String,
    pub reason: Option<String>,
    pub place: Option<String>,
}

impl NoticeCard {
    pub fn plain(&self) -> String {
        let (project, title, status) = (&self.project, &self.title, &self.status);
        let mut text = format!("프로젝트: {project}\n일감: {title}\n상태: {status}");
        for (name, more) in [("이유", &self.reason), ("볼 곳", &self.place)] {
            if let Some(more) = more {
                text.push_str(&format!("\n{name}: {more}"));
            }
        }
        text
    }
}
