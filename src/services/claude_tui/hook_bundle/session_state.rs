use std::path::Path;

pub(super) const RELAY_ENV: &str = "AGENTDESK_SESSION_STATE_HOOK";

const FILES: [(&str, &str); 3] = [
    (
        ".claude-plugin/plugin.json",
        r#"{"name":"agentdesk-session-state","version":"0.1.0","description":"Relays session.state to AgentDesk"}"#,
    ),
    ("hooks/hooks.json", r#"{"modules":["./register.ts"]}"#),
    (
        "hooks/register.ts",
        r#"export const register = on => {
  on('session.state', async ($, e, next) => {
    const relay = await $.env.get('AGENTDESK_SESSION_STATE_HOOK')
    if (relay) {
      const stdin = JSON.stringify({ status: e.status, waiting_for: e.waitingFor })
      await $.process.run(['/bin/sh', '-c', relay], { stdin })
    }
    return next(e)
  })
}
"#,
    ),
];

pub(in crate::services::claude_tui) fn write_plugin(root: &Path) -> Result<(), String> {
    for (name, text) in FILES {
        let path = root.join(name);
        if std::fs::read_to_string(&path).is_ok_and(|current| current == text) {
            continue;
        }
        crate::domain::atomic_write::prepare(&path, text)
            .and_then(|prepared| prepared.publish())
            .map_err(|failed| {
                format!(
                    "write session state plugin {}: {}",
                    path.display(),
                    failed.error
                )
            })?;
    }
    Ok(())
}
