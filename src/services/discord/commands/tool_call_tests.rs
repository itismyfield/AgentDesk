use std::sync::Mutex;

use super::*;

struct FakeContext {
    root: tempfile::TempDir,
    authorized: bool,
    kind: Option<RuntimeHandoffKind>,
    global: bool,
    replies: Mutex<Vec<(String, bool)>>,
}

impl FakeContext {
    fn new(kind: Option<RuntimeHandoffKind>) -> Self {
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
    fn kind(&self) -> Option<RuntimeHandoffKind> {
        self.kind
    }
    fn root(&self) -> Option<PathBuf> {
        Some(self.root.path().to_path_buf())
    }
    fn global_enabled(&self) -> bool {
        self.global
    }
    async fn reply(&self, content: String, ephemeral: bool) -> Result<(), Error> {
        self.replies.lock().unwrap().push((content, ephemeral));
        Ok(())
    }
}

#[tokio::test]
async fn auth_rejection_has_no_reply_or_files() {
    let mut ctx = FakeContext::new(Some(RuntimeHandoffKind::ClaudeTui));
    ctx.authorized = false;
    for action in [
        ToolCallAction::On,
        ToolCallAction::Off,
        ToolCallAction::Status,
    ] {
        run(&ctx, action).await.unwrap();
    }
    assert!(ctx.replies.lock().unwrap().is_empty());
    assert_eq!(std::fs::read_dir(ctx.root.path()).unwrap().count(), 0);
}

