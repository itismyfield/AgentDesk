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

pub const CARD_ITEMS: usize = 12;
pub const AWAY: &str = "503 Bot Unavailable";

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct CardItem {
    pub key: String,
    pub title: String,
    pub url: String,
}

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<CardItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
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
            "alarm" => ("실패", "{단계}"),
            "stopped" => ("멈춤", "하지 않기로 했어요"),
            "paused" => ("멈춤", "{단계}"),
            "merges" => ("머지", "{단계}에 {수}개 머지됐어요"),
            "person" => ("멈춤", "{단계}에 답해 주세요"),
            "project_login" => ("멈춤", "다시 로그인해 주세요"),
            "blocked" => ("멈춤", "{단계}에서 막힌 일을 풀어 주세요"),
            "decision_result" => ("멈춤", "결론 대기"),
            "released" => ("진행 중", "시작해요"),
            "unordered" => ("멈춤", "남은 앞 일감을 기다려요"),
            "gave_up" | "stuck" => ("실패", "{단계}에서 실패해 멈췄어요"),
            "stalled" => ("멈춤", "{단계}에서 {수}분 넘게 멈춰 있어요"),
            "prestart" => ("멈춤", "{단계} 시작을 {수}분 넘게 기다리고 있어요"),
            "returned" => ("진행 중", "되돌아와 {단계} 단계를 {수}번째로 시작했어요"),
            _ => ("실패", "{단계}에서 실패했어요"),
        };
        let count = self.count.unwrap_or(self.items.len() as i64).to_string();
        let stage = self.stage.as_deref().unwrap_or("진행");
        (tone, text.replace("{수}", &count).replace("{단계}", stage))
    }

    pub fn plain(&self) -> String {
        let mut text = self.headline().1;
        let titles = (self.items.is_empty().then_some(&self.title).into_iter())
            .chain(self.items.iter().map(|item| &item.title));
        for part in titles.chain(&self.reason).chain(&self.project) {
            text.push_str(" · ");
            text.push_str(part);
        }
        text
    }
}
