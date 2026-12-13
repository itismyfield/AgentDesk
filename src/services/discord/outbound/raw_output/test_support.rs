use poise::serenity_prelude as serenity;
use serde_json::json;

pub use crate::services::discord::krx_tui_o_test_host::repost_io_support::{
    CHANNEL, Mock, Reply, reply,
};

pub fn isolated(test: &str) -> bool {
    if std::env::var("ADK_RAW_OUTPUT_TEST").is_ok() {
        return false;
    }
    let root = tempfile::tempdir().unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("ADK_RAW_OUTPUT_TEST", test)
        .env("AGENTDESK_ROOT_DIR", root.path())
        .env_remove("AGENTDESK_CONFIG")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&result.stdout).contains("running 1 test"));
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    true
}

pub fn message(id: u64) -> Reply {
    reply(
        "200 OK",
        &[],
        &json!({
            "id":id.to_string(), "channel_id":CHANNEL.to_string(), "content":"body",
            "author":{"id":"42","username":"bot","discriminator":"0001","avatar":null},
            "timestamp":"2026-11-02T00:00:00+00:00","edited_timestamp":null,
            "tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],
            "attachments":[],"embeds":[],"pinned":false,"type":0
        })
        .to_string(),
    )
}

pub fn client(mock: &Mock) -> serenity::Http {
    serenity::HttpBuilder::new("test-token")
        .proxy(mock.base.clone())
        .ratelimiter_disabled(true)
        .build()
}
