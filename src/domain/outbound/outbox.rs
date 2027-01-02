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

pub const CARD_NOTICE_VERSION: u8 = 2;

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct CardNotice {
    pub version: u8,
    pub kind: String,
    pub stage: Option<String>,
    pub count: Option<i64>,
    pub title: String,
    pub reason: Option<String>,
    pub project: Option<String>,
    pub links: Vec<(String, String)>,
}

impl CardNotice {
    pub fn new(
        kind: &str,
        title: String,
        project: Option<&str>,
        links: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        Self {
            version: CARD_NOTICE_VERSION,
            kind: kind.to_owned(),
            title,
            project: project.map(str::to_owned),
            links: links.into_iter().collect(),
            ..Self::default()
        }
    }

    pub fn headline(&self) -> (&'static str, String) {
        let (tone, text) = match &*self.kind {
            "merged" => ("머지", "머지됐어요"),
            "released" => ("진행 중", "시작해요"),
            "unordered" => ("멈춤", "남은 앞 일감을 기다려요"),
            "project_done" => ("완료", "마지막 일감까지 마쳤어요"),
            "project_login" => ("멈춤", "다시 로그인해야 해요"),
            "worktree_kept" => ("멈춤", "끝난 일감의 작업 폴더를 남겨 뒀어요"),
            "decision_result" => ("멈춤", "결론 대기"),
            "retrying" => ("진행 중", "{단계}에서 실패해 다시 하고 있어요"),
            "gave_up" | "stuck" => ("실패", "{단계}에서 실패해 멈췄어요"),
            "person" => ("멈춤", "{단계}에서 사람의 답을 기다려요"),
            "stalled" => ("멈춤", "{단계}에서 {수}분 넘게 멈춰 있어요"),
            "prestart" => ("멈춤", "{단계} 시작을 {수}분 넘게 기다리고 있어요"),
            "returned" => ("진행 중", "되돌아와 {단계} 단계를 {수}번째로 시작했어요"),
            _ => ("실패", "{단계}에서 실패했어요"),
        };
        let count = self.count.unwrap_or_default().to_string();
        let stage = self.stage.as_deref().unwrap_or("진행");
        (tone, text.replace("{수}", &count).replace("{단계}", stage))
    }

    pub fn plain(&self) -> String {
        let mut text = format!("{} · {}", self.headline().1, self.title);
        for part in self.reason.iter().chain(&self.project) {
            text.push_str(" · ");
            text.push_str(part);
        }
        text
    }
}
