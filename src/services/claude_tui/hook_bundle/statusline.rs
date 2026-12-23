use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const WRAPPER: &str = r#"
import hashlib, json, os, pathlib, subprocess, sys, tempfile, time

raw = sys.stdin.buffer.read()
original = None
try:
    config_dir = os.environ.get('CLAUDE_CONFIG_DIR') or str(pathlib.Path.home() / '.claude')
    with open(pathlib.Path(config_dir) / 'settings.json', encoding='utf-8') as stream:
        status = json.load(stream).get('statusLine')
    if isinstance(status, dict) and status.get('type') == 'command':
        command = status.get('command')
        if isinstance(command, str) and command.strip():
            original = command
except Exception:
    pass

def atomic_json(path, data):
    descriptor, temporary = tempfile.mkstemp(prefix='.statusline-', suffix='.tmp', dir=path.parent)
    try:
        with os.fdopen(descriptor, 'w', encoding='utf-8') as stream:
            json.dump(data, stream)
        os.replace(temporary, path)
    except BaseException:
        os.unlink(temporary)
        raise

cache = output = None
try:
    value = json.loads(raw)
    session = value.get('session_id')
    if isinstance(session, str) and session:
        directory = pathlib.Path(sys.argv[1])
        directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        target = directory / (hashlib.sha256(session.encode()).hexdigest() + '.json')
        atomic_json(target, {'session_id': session, 'rate_limits': value.get('rate_limits'),
                             'model': value.get('model'), 'effort': value.get('effort'),
                             'fast_mode': value.get('fast_mode'), 'written_at': time.time()})
        if original is not None:
            value.pop('written_at', None)
            value.pop('timestamp', None)
            if isinstance(value.get('cost'), dict):
                value['cost'].pop('total_duration_ms', None)
            display = [original, config_dir, os.getcwd(), os.getenv('COLUMNS'), os.getenv('LINES'), value]
            key = hashlib.sha256(json.dumps(display, sort_keys=True).encode()).hexdigest()
            lock = target.with_suffix('.lock').open('a+b')
            if os.name == 'nt':
                import msvcrt
                msvcrt.locking(lock.fileno(), msvcrt.LK_LOCK, 1)
            else:
                import fcntl
                fcntl.flock(lock, fcntl.LOCK_EX)
            now = time.time()
            cache = target.with_suffix('.display')
            with cache.open(encoding='utf-8') as stream:
                previous, at, rc, encoded = json.load(stream)
            if previous == key and 0 <= now - at < 60 and type(rc) is int:
                output = bytes.fromhex(encoded)
except Exception:
    pass

if original is not None:
    if cache is None:
        sys.exit(subprocess.run(original, shell=True, input=raw).returncode)
    if output is None:
        result = subprocess.run(original, shell=True, input=raw, stdout=subprocess.PIPE)
        output, rc = result.stdout, result.returncode
        try:
            atomic_json(cache, [key, now, rc, output.hex()])
        except OSError:
            pass
    sys.stdout.buffer.write(output)
    sys.exit(rc)
"#;

pub fn record_dir() -> PathBuf {
    std::env::temp_dir().join("agentdesk-claude-rate-limits")
}

pub fn record_path(root: &Path, session: &str) -> PathBuf {
    root.join(format!("{:x}.json", Sha256::digest(session.as_bytes())))
}

/// Also re-runs on a timer: an idle session emits no update events, and a live settings change
/// is confirmed only by a record written after it.
pub(super) fn settings(root: &Path) -> Value {
    let wrapper = if crate::config::test_instance::environment::claude_login_enabled() {
        WRAPPER.replace(
            "try:\n    config_dir",
            "try:\n    raise RuntimeError(\"isolated status line\")\n    config_dir",
        )
    } else {
        WRAPPER.to_owned()
    };
    json!({
        "type": "command",
        "refreshInterval": 5,
        "command": format!("python3 -c {} {}", super::shell_quote(&wrapper),
            super::shell_quote(&root.to_string_lossy())),
    })
}

pub(super) fn hook_settings(
    config: &super::HookBundleConfig,
    hooks: serde_json::Map<String, Value>,
) -> Value {
    let mut value = json!({"hooks": hooks, "statusLine": settings(&record_dir())});
    if config.provider == "claude"
        && crate::config::test_instance::environment::claude_startup_prompt_accepted(
            &config.endpoint,
        )
    {
        // Only the prepared acknowledgement enters flag settings; user hooks and MCP stay excluded.
        value["skipDangerousModePermissionPrompt"] = json!(true);
    }
    value
}

#[cfg(all(test, unix))]
#[path = "statusline_tests.rs"]
mod tests;
