use std::sync::Mutex;

use super::*;

struct FakeContext {
    root: tempfile::TempDir,
    authorized: bool,
    kind: Option<ProviderKind>,
    global: bool,
    replies: Mutex<Vec<(String, bool)>>,
}

impl FakeContext {
    fn new(kind: Option<ProviderKind>) -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
            authorized: true,
            kind,
            global: true,
            replies: Mutex::new(Vec::new()),
        }
    }
}

impl CommandContext for FakeContext {
    async fn authorized(&self) -> bool {
        self.authorized
    }
    fn channel(&self) -> u64 {
        123
    }
    fn user(&self) -> u64 {
        456
    }
    fn kind(&self) -> Option<ProviderKind> {
        self.kind.clone()
    }
    fn root(&self) -> Option<PathBuf> {
        Some(self.root.path().to_path_buf())
    }
    fn global_enabled(&self, display: Display) -> bool {
        display == Display::Thinking || self.global
    }
    async fn reply(&self, content: String, ephemeral: bool) -> Result<(), Error> {
        self.replies.lock().unwrap().push((content, ephemeral));
        Ok(())
    }
}

#[tokio::test]
async fn auth_rejection_has_no_reply_or_files() {
    let mut ctx = FakeContext::new(Some(ProviderKind::Claude));
    ctx.authorized = false;
    for action in [Some(Level::Detail), Some(Level::Off), None] {
        run(&ctx, Display::Tool, action).await.unwrap();
    }
    assert!(ctx.replies.lock().unwrap().is_empty());
    assert_eq!(std::fs::read_dir(ctx.root.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn non_o_channel_creates_no_hidden_override() {
    let ctx = FakeContext::new(None);
    for action in [Some(Level::Detail), Some(Level::Off), None] {
        run(&ctx, Display::Tool, action).await.unwrap();
    }
    assert_eq!(std::fs::read_dir(ctx.root.path()).unwrap().count(), 0);
    assert!(
        ctx.replies
            .lock()
            .unwrap()
            .iter()
            .all(|(text, _)| text.contains("O 출력 채널이 아니라"))
    );
}

#[tokio::test]
async fn claude_and_codex_save_public_toggles_and_report_private_status_metadata() {
    for kind in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        let ctx = FakeContext::new(Some(kind));
        run(&ctx, Display::Tool, Some(Level::Off)).await.unwrap();
        let stored = Display::Tool.status(ctx.root.path(), 123).unwrap().unwrap();
        assert_eq!(stored.enabled, Level::Off);
        assert_eq!(stored.by, 456);
        run(&ctx, Display::Tool, None).await.unwrap();
        run(&ctx, Display::Tool, Some(Level::Detail)).await.unwrap();
        let replies = ctx.replies.lock().unwrap();
        assert!(!replies[0].1);
        assert!(replies[0].0.contains("진행 중인 묶음"));
        assert!(replies[1].1);
        assert!(replies[1].0.contains("채널 설정"));
        assert!(replies[1].0.contains("<@456>"));
        assert!(!replies[2].1);
        assert_eq!(
            Display::Tool
                .status(ctx.root.path(), 123)
                .unwrap()
                .unwrap()
                .enabled,
            Level::Detail
        );
    }
}

#[tokio::test]
async fn published_sync_failure_response_and_status_match_the_live_value() {
    let mut ctx = FakeContext::new(Some(ProviderKind::Claude));
    ctx.global = false;
    let failure = crate::services::tui_o::store::fault::plant(
        ctx.root.path(),
        crate::services::tui_o::store::fault::Step::ReplaceDirSync,
        std::io::ErrorKind::Other,
        Some(1),
    );
    run(&ctx, Display::Tool, Some(Level::Detail)).await.unwrap();
    drop(failure);
    run(&ctx, Display::Tool, None).await.unwrap();
    let replies = ctx.replies.lock().unwrap();
    assert!(replies[0].0.contains("현재 설정은 적용됐지만"));
    assert!(replies[0].0.contains("실효값은 끔"));
    assert!(
        replies[1]
            .0
            .contains("도구 카드: off · 근거: 설정 전체 차단")
    );
}

#[tokio::test]
async fn thinking_on_off_and_status_are_independent_of_tool_cards_on_every_provider() {
    for kind in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        let mut ctx = FakeContext::new(Some(kind));
        ctx.global = false;
        for (display, action) in [
            (Display::Thinking, None),
            (Display::Tool, Some(Level::Off)),
            (Display::Thinking, Some(Level::Off)),
            (Display::Thinking, None),
            (Display::Thinking, Some(Level::Detail)),
            (Display::Tool, None),
        ] {
            run(&ctx, display, action).await.unwrap();
        }
        let replies = ctx.replies.lock().unwrap();
        assert!(replies[0].1 && replies[0].0.starts_with("생각 줄: 켬 · 근거: 기본값"));
        assert!(replies[3].1 && replies[3].0.starts_with("생각 줄: 끔 · 근거: 채널 설정"));
        assert!(replies[4].0.starts_with("생각 줄: 켬"));
        assert!(replies[5].0.starts_with("도구 카드: off"));
    }
}

#[tokio::test]
async fn minimal_is_saved_and_reported_for_every_supported_provider() {
    for kind in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        let ctx = FakeContext::new(Some(kind));
        run(&ctx, Display::Tool, None).await.unwrap();
        run(&ctx, Display::Tool, Some(Level::Minimal))
            .await
            .unwrap();
        run(&ctx, Display::Tool, None).await.unwrap();
        let replies = ctx.replies.lock().unwrap();
        assert!(replies[0].1 && replies[0].0.starts_with("도구 카드: detail"));
        assert!(!replies[1].1 && replies[1].0.starts_with("도구 카드: minimal"));
        assert!(replies[2].1 && replies[2].0.starts_with("도구 카드: minimal"));
        assert_eq!(
            Display::Tool
                .status(ctx.root.path(), 123)
                .unwrap()
                .unwrap()
                .enabled,
            Level::Minimal
        );
    }
}
