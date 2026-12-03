//! Busy-turn injection behind the real deliver entry: switch, holder and backlog vetoes, the
//! mailbox schedules around them, and a scripted tmux standing in for the pane.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

pub(crate) use super::inject::test_hook as inject_hook;
use super::inject::{self, InjectMode, test_hook};
use super::{HumanInputRequest, deliver_human_input};
use crate::domain::human_input::{HumanInputDelivery, HumanInputError};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::SharedData;
use crate::services::discord::health::HealthRegistry;
use crate::services::discord::health::test_support::LogSink;
use crate::services::discord::inflight::{InflightTurnState, TurnSource};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::{ActiveTurnKind, Intervention};
pub(crate) use test_hook::start_without_gateway;

const BORDER: &str = "────────────────────────────────────────────────────────────";
const FOOTER: &str = "  ⏵⏵ bypass permissions on (shift+tab to cycle)";
const SPINNER: &str = "✻ Thinking… (12s · esc to interrupt)";
const BUSY_TURN: &str = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"go\"}}\n\
    {\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"working\"}]}}\n";

/// Scripted `tmux` of `size` (80,24) pasting only at `live`: folded, or flat with `draw`/`draw.rows`;
/// Enter records the complete submitted buffer, or the `receipt` JSON line with `@BODY@` as it and
/// `@HEAD@` as its header line. `gate`/`hold` park keys/capture until `go`.
const FAKE_TMUX: &str = r##"#!/bin/sh
d='@D@'
echo "$*" >> "$d/log"
case "$2" in
display-message) for last do :; done; case "$last" in '#{pane_dead}') printf ' 0 \n' ;; *) echo "$(cat "$d/attach"),,$(cat "$d/size" 2>/dev/null || echo 80,24)" ;; esac ;;
capture-pane)
  if [ -f "$d/hold" ]; then
    rm -f "$d/hold"; touch "$d/at_hold"; i=0
    while [ ! -f "$d/go" ] && [ $i -lt 200 ]; do sleep 0.05; i=$((i+1)); done
  fi
  if [ -f "$d/pasted" ]; then cat "$d/cap.pasted"; else cat "$d/cap.before"; fi ;;
load-buffer) for last do :; done; cp "$last" "$d/buffer"; printf '%s\n' "${4#agentdesk-busy-inject-}" > "$d/nonce" ;;
if-shell)
  a=$(cat "$d/attach")
  if [ "$a" != 0 ]; then echo "agentdesk-busy-inject-vetoed $a"; exit 0; fi
  live=$(cat "$d/live" 2>/dev/null || cat "$d/size" 2>/dev/null || echo 80,24)
  case "$6" in *pane_width*)
    case "$6" in *"#{==:#{pane_width},${live%,*}}"*"#{==:#{pane_height},${live#*,}}"*) ;;
    *) echo "agentdesk-busy-inject-vetoed 0"; exit 0 ;; esac ;; esac
  if [ -f "$d/gate" ]; then
    touch "$d/at_gate"; i=0
    while [ ! -f "$d/go" ] && [ $i -lt 80 ]; do sleep 0.05; i=$((i+1)); done
  fi
  [ -f "$d/fail_paste" ] && exit 1
  echo "$7" >> "$d/keys"
  case "$7" in
  paste-buffer*)
    touch "$d/pasted"
    [ -f "$d/draw" ] && {
      cat "$d/draw"
      if [ -f "$d/draw.first" ]; then cat "$d/draw.first"; else printf '\342\235\257\302\240%s\n' "$(head -n 1 "$d/buffer")"; fi
      if [ -f "$d/draw.rows" ]; then cat "$d/draw.rows"; else awk 'NR > 1 { print ($0 == "" ? "" : "  " $0) }' "$d/buffer"; fi
      cat "$d/draw.tail"; } > "$d/cap.pasted" ;;
  send-keys*) python3 -c 'import json,os,sys; b=open(sys.argv[1]).read(); t=sys.argv[2]
r=open(t).read().strip() if os.path.exists(t) else json.dumps({"type":"queue-operation","operation":"enqueue","content":"@BODY@","sessionId":"6245","timestamp":"2026-10-06T00:00:00.000Z"})
e=lambda v: json.dumps(v)[1:-1]
print(r.replace("@BODY@", e(b)).replace("@HEAD@", e(b.split("\n")[0])))' "$d/buffer" "$d/receipt" >> "$d/@T@" ;;
  esac ;;
send-keys|paste-buffer)
  if [ -f "$d/gate" ]; then
    touch "$d/at_gate"; i=0
    while [ ! -f "$d/go" ] && [ $i -lt 80 ]; do sleep 0.05; i=$((i+1)); done
  fi
  [ -f "$d/fail_paste" ] && exit 1
  shift; echo "$*" >> "$d/keys"
  case "$1" in
  paste-buffer*)
    touch "$d/pasted"
    [ -f "$d/draw" ] && {
      cat "$d/draw"
      if [ -f "$d/draw.first" ]; then cat "$d/draw.first"; else printf '\342\235\257\302\240%s\n' "$(head -n 1 "$d/buffer")"; fi
      if [ -f "$d/draw.rows" ]; then cat "$d/draw.rows"; else awk 'NR > 1 { print ($0 == "" ? "" : "  " $0) }' "$d/buffer"; fi
      cat "$d/draw.tail"; } > "$d/cap.pasted" ;;
  send-keys*) python3 -c 'import json,os,sys; b=open(sys.argv[1]).read(); t=sys.argv[2]
r=open(t).read().strip() if os.path.exists(t) else json.dumps({"type":"queue-operation","operation":"enqueue","content":"@BODY@","sessionId":"6245","timestamp":"2026-10-06T00:00:00.000Z"})
e=lambda v: json.dumps(v)[1:-1]
print(r.replace("@BODY@", e(b)).replace("@HEAD@", e(b.split("\n")[0])))' "$d/buffer" "$d/receipt" >> "$d/@T@" ;;
  esac ;;
esac
exit 0
"##;

/// A scripted pane with a busy transcript, the TUI-direct row and Claude binding naming it, and
/// the switch forced for its channel until dropped.
pub(crate) struct InjectPane {
    dir: tempfile::TempDir,
    channel: u64,
    stash_allowlist: Option<crate::services::claude_tui::busy_inject::StashChannelGuard>,
}

impl InjectPane {
    /// The pane's Claude session, which names its transcript file as Claude does.
    pub(crate) const SESSION: &str = "0b5ac7e2-6d1f-4a3e-9c84-2f7d1e6a9b30";
    pub(crate) const TRANSCRIPT: &str = "0b5ac7e2-6d1f-4a3e-9c84-2f7d1e6a9b30.jsonl";

    pub(crate) fn new(channel: u64, mode: &str) -> Self {
        let root = Path::new(crate::runtime_layout::REPO_ROOT).join("target/busy-inject-tmp");
        fs::create_dir_all(&root).unwrap();
        let pane = Self {
            dir: tempfile::tempdir_in(root).unwrap(),
            channel,
            stash_allowlist: None,
        };
        pane.set(Self::TRANSCRIPT, BUSY_TURN);
        pane.set("attach", "0");
        pane.set(
            "cap.before",
            &format!("⏺ Working on it.\n\n{SPINNER}\n\n{BORDER}\n❯\u{00a0}\n{BORDER}\n{FOOTER}"),
        );
        pane.draw_paste(None);
        let program = pane.path("tmux");
        pane.set(
            "tmux",
            &FAKE_TMUX
                .replace("@D@", &pane.dir.path().display().to_string())
                .replace("@T@", Self::TRANSCRIPT),
        );
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let session = pane.session();
        let mut row = InflightTurnState::new(
            ProviderKind::Claude,
            channel,
            None,
            0,
            0,
            0,
            "typed over ssh".to_string(),
            None,
            Some(session.clone()),
            None,
            None,
            0,
        );
        row.turn_source = TurnSource::ExternalInput;
        crate::services::discord::inflight::save_inflight_state_create_new(&row)
            .expect("external turn row");
        let binding = crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: pane.path(Self::TRANSCRIPT).display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: None,
            last_offset: 0,
            relay_last_offset: None,
        };
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(&session, binding);
        test_hook::set(channel, InjectMode::parse(Some(mode)), program);
        pane
    }

    /// Uses the shared stash simulator with four attached clients and an exact multiline draft.
    pub(crate) fn stash(&mut self, draft: &str, allowlisted: bool) {
        use crate::services::claude_tui::busy_inject::{FAKE_STASH_TUI, StashChannelGuard};
        self.stash_allowlist = allowlisted.then(|| StashChannelGuard::new(self.channel));
        let script = FAKE_STASH_TUI
            .replace("@D@", &self.dir.path().display().to_string())
            .replace("@T@", &self.path(Self::TRANSCRIPT).display().to_string());
        self.set("tmux", &script);
        for (name, value) in [
            ("attached", "4".to_string()),
            ("last", "100".to_string()),
            ("width", "160".to_string()),
            ("height", "50".to_string()),
            ("cursor_x", "3".to_string()),
            ("cursor_y", "20".to_string()),
            ("head", format!("⏺ Working on it.\n\n{SPINNER}\n")),
            ("border", format!("{BORDER}\n")),
            ("prompt", "❯\u{00a0}".to_string()),
            ("footer", format!("{FOOTER}\n")),
            ("stashrow", format!("{:>58}\n", "› stashed")),
            ("placeholder", "Try \"edit <filepath> to...\"".to_string()),
            ("composer", draft.to_string()),
        ] {
            self.set(name, &value);
        }
        assert_eq!(self.read("attached").as_deref(), Some("4"));
    }

    pub(crate) fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.path(name)).ok()
    }

    pub(crate) fn applied(&self) -> Vec<String> {
        self.lines("applied")
    }

    pub(crate) fn alarm_count(&self, event_type: &str) -> usize {
        let session = self.session();
        crate::services::observability::events::recent(usize::MAX)
            .into_iter()
            .filter(|event| event.event_type == event_type)
            .filter(|event| {
                event.channel_id == Some(self.channel)
                    || event.payload["tmux_session"].as_str() == Some(session.as_str())
            })
            .count()
    }

    pub(crate) fn records(&self) -> Vec<String> {
        self.lines(Self::TRANSCRIPT)
            .into_iter()
            .skip(2)
            .map(|line| {
                let record: serde_json::Value = serde_json::from_str(&line).unwrap();
                record["content"].as_str().unwrap().to_string()
            })
            .collect()
    }

    /// The tmux name the channel name `inject-<channel>` resolves to.
    pub(crate) fn session(&self) -> String {
        ProviderKind::Claude.build_tmux_session_name(&format!("inject-{}", self.channel))
    }

    /// Rewrites the channel's row with another source and user message id.
    pub(in crate::services::discord) fn reseat_row(&self, source: TurnSource, message: u64) {
        let provider = ProviderKind::Claude;
        let load = crate::services::discord::inflight::load_inflight_state_read_only;
        let mut row = load(&provider, self.channel).expect("seeded row");
        (row.turn_source, row.user_msg_id) = (source, message);
        crate::services::discord::inflight::save_inflight_state(&row).expect("reseated row");
    }

    /// Rewrites the channel's row without its start offset, so it names no single turn.
    pub(crate) fn unname_turn(&self) {
        let provider = ProviderKind::Claude;
        let load = crate::services::discord::inflight::load_inflight_state_read_only;
        let mut row = load(&provider, self.channel).expect("seeded row");
        row.turn_start_offset = None;
        crate::services::discord::inflight::save_inflight_state(&row).expect("unnamed row");
    }

    /// The seeded row's `(started_at, turn_start_offset)`.
    pub(crate) fn row_start(&self) -> (String, Option<u64>) {
        let load = crate::services::discord::inflight::load_inflight_state_read_only;
        let row = load(&ProviderKind::Claude, self.channel).expect("seeded row");
        (row.started_at, row.turn_start_offset)
    }

    /// The hidden attempt id from the tmux buffer name; it is absent from visible input.
    pub(crate) fn nonce(&self) -> Option<String> {
        self.read("nonce").map(|id| id.trim().to_string())
    }

    /// Leaves only the channel name to name the pane.
    pub(in crate::services::discord) async fn drop_row(&self, shared: &SharedData) {
        crate::services::discord::inflight::clear_inflight_state(
            &ProviderKind::Claude,
            self.channel,
        );
        let name = format!("inject-{}", self.channel);
        let map = crate::services::discord::host_defer_gate::tests::map_channel;
        map(shared, ChannelId::new(self.channel), &name).await;
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub(crate) fn set(&self, name: &str, value: &str) {
        fs::write(self.path(name), value).unwrap();
    }

    fn lines(&self, name: &str) -> Vec<String> {
        let text = fs::read_to_string(self.path(name)).unwrap_or_default();
        text.lines().map(str::to_string).collect()
    }

    /// The composer after the paste shows a folded placeholder of `lines` line breaks.
    pub(crate) fn fold_paste(&self, lines: usize) {
        match fs::remove_file(self.path("draw")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove fixture flat drawing: {error}"),
        }
        let folded = format!("[Pasted text #1 +{lines} lines]");
        let pane =
            format!("⏺ Working on it.\n\n{SPINNER}\n\n{BORDER}\n❯ {folded}\n{BORDER}\n{FOOTER}");
        self.set("cap.pasted", &pane);
    }

    /// The composer after the paste shows it flat: continuation rows two columns in, or `rows`.
    fn draw_paste(&self, rows: Option<&[String]>) {
        if let Some(rows) = rows {
            self.set("draw.rows", &format!("{}\n", rows.join("\n")));
        }
        self.set(
            "draw",
            &format!("⏺ Working on it.\n\n{SPINNER}\n\n{BORDER}\n"),
        );
        self.set("draw.tail", &format!("{BORDER}\n{FOOTER}"));
    }

    pub(crate) fn tmux_calls(&self) -> usize {
        self.lines("log").len()
    }

    /// Paste and Enter commands the server applied.
    pub(crate) fn keys(&self) -> Vec<String> {
        let first_word = |line: String| line.split_whitespace().next().unwrap_or("").to_string();
        self.lines("keys").into_iter().map(first_word).collect()
    }

    /// Whether a decoded submission contains exactly the complete pasted buffer.
    pub(crate) fn transcript_recorded_the_paste(&self) -> bool {
        let Some(buffer) = self.read("buffer").filter(|text| !text.is_empty()) else {
            return false;
        };
        self.records().iter().any(|record| record == &buffer)
    }
}

impl Drop for InjectPane {
    fn drop(&mut self) {
        test_hook::clear(self.channel);
    }
}

/// A Claude bot on `channels`, owner 100 and allowed author 200, with `pool` for the host guard.
pub(crate) async fn register_inject_runtime(
    registry: &HealthRegistry,
    channels: &[u64],
    pool: Option<sqlx::PgPool>,
) -> Arc<SharedData> {
    register_inject_runtime_for_provider(registry, channels, pool, ProviderKind::Claude).await
}

pub(crate) async fn register_inject_runtime_for_provider(
    registry: &HealthRegistry,
    channels: &[u64],
    pool: Option<sqlx::PgPool>,
    provider: ProviderKind,
) -> Arc<SharedData> {
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(pool);
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    {
        let mut settings = shared.settings.write().await;
        settings.provider = provider.clone();
        settings.owner_user_id = Some(100);
        settings.allowed_user_ids = vec![200];
        settings.allowed_channel_ids = channels.to_vec();
    }
    registry
        .register(provider.as_str().to_string(), shared.clone())
        .await;
    shared
}

/// A fake Discord API for this thread while it lives: every channel is in server 1, whose members
/// are all nicknamed `nick`, and every Discord message is `writer`'s.
pub(crate) struct NameRest {
    _rest: crate::services::discord::shared_state::test_rest::Guard,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for NameRest {
    fn drop(&mut self) {
        self.server.abort();
    }
}

pub(crate) async fn name_rest(nick: &'static str, writer: u64) -> NameRest {
    use axum::response::IntoResponse;
    use serde_json::json;
    let user = |id: &str| json!({"id": id, "username": "username", "discriminator": "0"});
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| async move {
        let path = uri.path();
        if let Some(id) = path.strip_prefix("/api/v10/guilds/1/members/") {
            let member = json!({"user": user(id), "nick": nick, "roles": [], "deaf": false,
                "mute": false, "flags": 0});
            return axum::Json(member).into_response();
        }
        let rest = path.strip_prefix("/api/v10/channels/").unwrap_or_default();
        if let Some((channel, id)) = rest.split_once("/messages/") {
            let message = json!({"id": id, "channel_id": channel, "author": user(&writer.to_string()),
                "content": "", "timestamp": "2026-07-26T00:00:00.000000+00:00",
                "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
                "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0});
            return axum::Json(message).into_response();
        }
        let channel = json!({"id": rest, "type": 0, "name": "inject", "guild_id": "1",
            "position": 0, "permission_overwrites": [], "nsfw": false, "parent_id": null});
        axum::Json(channel).into_response()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = poise::serenity_prelude::HttpBuilder::new("inject-test-token")
        .proxy(proxy)
        .ratelimiter_disabled(true)
        .build();
    let rest = crate::services::discord::shared_state::test_rest::install(Arc::new(http));
    NameRest {
        _rest: rest,
        server,
    }
}

/// `<delivery> <reason> [veto=..]` for compact expectations.
async fn deliver(registry: &HealthRegistry, channel: u64) -> String {
    deliver_text(registry, channel, "status?").await
}

async fn deliver_text(registry: &HealthRegistry, channel: u64, text: &str) -> String {
    let request = HumanInputRequest {
        channel_id: ChannelId::new(channel),
        provider: ProviderKind::Claude,
        text: text.to_string(),
        author_id: 200,
        source: "imessage".to_string(),
        metadata: None,
        channel_name_hint: None,
    };
    match deliver_human_input(registry, request).await {
        Ok(HumanInputDelivery::Queued {
            reason,
            inject_veto,
            ..
        }) => format!("queued {reason} veto={}", inject_veto.unwrap_or_default()),
        Ok(HumanInputDelivery::Started { .. }) => "started".to_string(),
        other => format!("{other:?}"),
    }
}

/// Ends the turn holding the channel's mailbox slot.
pub(crate) async fn end_turn(shared: &SharedData, channel: u64) {
    shared
        .mailboxes
        .handle(ChannelId::new(channel))
        .hard_stop()
        .await;
}

pub(crate) async fn queue_texts(shared: &SharedData, channel: u64) -> Vec<String> {
    let snapshot =
        crate::services::discord::mailbox_snapshot(shared, ChannelId::new(channel)).await;
    let queue = snapshot.intervention_queue.iter();
    queue.map(|item| item.text.clone()).collect()
}

/// The intake's own state for a head it claimed, as PR1's front requeue rebuilds it.
fn intake_state(channel: u64, message: u64, token: Option<&CancelToken>) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Claude,
        channel,
        None,
        7,
        message,
        0,
        "earlier input".to_string(),
        None,
        None,
        None,
        None,
        0,
    );
    state.turn_nonce = token.and_then(|token| token.turn_nonce().map(str::to_owned));
    state.busy_followup_retry_user_msg_id = message;
    state.set_followup_requeue_context(None, false, false, Vec::new(), true);
    state
}

/// Intake's claim of its head, with the user id and message the requeue later names.
async fn claim(shared: &SharedData, channel: u64) -> Arc<CancelToken> {
    claim_kinded(shared, channel, ActiveTurnKind::UserOrAgent).await
}

/// A claim of `kind` on message `channel + 10`, as intake, a TUI-direct relay or a monitor takes it.
pub(crate) async fn claim_kinded(
    shared: &SharedData,
    channel: u64,
    kind: ActiveTurnKind,
) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::new());
    let (user, message) = (UserId::new(7), MessageId::new(channel + 10));
    let start = crate::services::discord::mailbox_try_start_turn_kinded;
    let channel = ChannelId::new(channel);
    assert!(start(shared, channel, token.clone(), user, message, kind).await);
    token
}

fn queued(message: u64) -> Intervention {
    let generation = crate::services::discord::runtime_store::process_generation();
    let id = MessageId::new(message);
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id: id,
        queued_generation: generation,
        source_message_ids: vec![id],
        source_message_queued_generations: vec![
            crate::services::turn_orchestrator::SourceMessageQueuedGeneration::user_instruction(
                id, generation,
            ),
        ],
        source_text_segments: Vec::new(),
        text: "earlier input".to_string(),
        mode: crate::services::turn_orchestrator::InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

/// Both source variants enter one stash effect; a Discord message retains its replay protection.
#[tokio::test(flavor = "current_thread")]
async fn discord_origin_uses_the_attached_stash_transaction_once_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let ch = 6_845_621;
    let registry = HealthRegistry::new();
    let shared = register_inject_runtime(&registry, &[ch], Some(pool)).await;
    let mut pane = InjectPane::new(ch, "external");
    let draft = "Discord와 아이메시지가 공유하는 사람 초안\n다음 줄";
    pane.stash(draft, true);
    let message = MessageId::new(ch + 100);
    let provider = ProviderKind::Claude;
    let claim_source = crate::services::discord::inject_disposition::claim_source;
    let guard = claim_source(&provider, message, std::time::Instant::now()).unwrap();
    let request = HumanInputRequest {
        channel_id: ChannelId::new(ch),
        provider: provider.clone(),
        text: "discord status?".into(),
        author_id: 200,
        source: "discord".into(),
        metadata: None,
        channel_name_hint: None,
    };
    let mut entry = queued(message.get());
    entry.author_id = UserId::new(200);
    entry.text = request.text.clone();
    let origin = inject::Origin::Discord {
        message,
        handback: Box::new((entry, format!("discord:{ch}:{message}"))),
        guard,
        name: "Ann [ops]".into(),
    };
    let result = inject::attempt(&shared, &request, origin).await;
    assert_eq!(result, inject::InjectAttempt::Injected { turn_id: None });
    assert_eq!(pane.applied(), ["C-s", "paste", "Enter"]);
    assert_eq!(pane.read("composer").as_deref(), Some(draft));
    assert!(pane.read("stash").is_none());
    let records = pane.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0], pane.read("buffer").unwrap());
    let nonce = pane.nonce().unwrap();
    assert_eq!(
        records[0],
        format!("[User: Ann (ops) (ID: 200) · {nonce}] discord status?")
    );
    assert!(queue_texts(&shared, ch).await.is_empty());
    assert!(claim_source(&provider, message, std::time::Instant::now()).is_none());
    assert_eq!(pane.records(), records);
}

#[tokio::test(flavor = "current_thread")]
async fn mixed_human_input_is_submitted_without_an_alert_or_later_hold_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let channel = 6_845_641;
    let registry = HealthRegistry::new();
    let shared = register_inject_runtime(&registry, &[channel], Some(pool)).await;
    let mut pane = InjectPane::new(channel, "external");
    pane.stash("", true);
    pane.set("human.after-paste", "type_text X");
    for payload in ["first status?", "later status?"] {
        assert_eq!(
            deliver_text(&registry, channel, payload).await,
            "Ok(Injected { turn_id: None })"
        );
        assert!(!crate::services::claude_tui::composer_lock::draft_guarded(
            &pane.session()
        ));
    }
    assert_eq!(pane.applied(), ["paste", "Enter", "paste", "Enter"]);
    assert_eq!(pane.alarm_count("busy_inject_unconfirmed"), 0);
    assert_eq!(pane.alarm_count("busy_inject_draft_unrecovered"), 0);
    assert!(queue_texts(&shared, channel).await.is_empty());
    let notices: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox WHERE reason_code='claude.input.preparation_hold'",
    )
    .fetch_one(shared.pg_pool.as_ref().unwrap())
    .await
    .unwrap();
    assert_eq!(notices, 0);
}

/// Injects `text` as Discord message `message` from author 200 through the live owner.
async fn discord_attempt(
    shared: &Arc<SharedData>,
    ch: u64,
    message: MessageId,
    text: &str,
) -> inject::InjectAttempt {
    let provider = ProviderKind::Claude;
    let claim_source = crate::services::discord::inject_disposition::claim_source;
    let guard = claim_source(&provider, message, std::time::Instant::now()).unwrap();
    let request = HumanInputRequest {
        channel_id: ChannelId::new(ch),
        provider,
        text: text.into(),
        author_id: 200,
        source: "discord".into(),
        metadata: None,
        channel_name_hint: None,
    };
    let mut entry = queued(message.get());
    entry.author_id = UserId::new(200);
    entry.text = request.text.clone();
    let origin = inject::Origin::Discord {
        message,
        handback: Box::new((entry, format!("discord:{ch}:{message}"))),
        guard,
        name: "Ann".into(),
    };
    inject::attempt(shared, &request, origin).await
}

/// `(result, keys, received, disposition, alerts, queued)` after one paste of `text` whose first
/// `ignored` Enters the TUI ignores.
async fn ignored_enter_case(
    shared: &Arc<SharedData>,
    pane: &InjectPane,
    message: MessageId,
    text: &str,
    ignored: &str,
) -> (
    inject::InjectAttempt,
    String,
    bool,
    Option<crate::services::discord::inject_disposition::InjectionOutcome>,
    usize,
    usize,
) {
    let provider = ProviderKind::Claude;
    let disposition = crate::services::discord::inject_disposition::terminal;
    pane.set("drop.Enter", ignored);
    let before = submissions(pane).len();
    let result = discord_attempt(shared, pane.channel, message, text).await;
    let buffer = pane.read("buffer").unwrap();
    // Only rows written during this attempt count, so an earlier equal body cannot pass for it.
    let received = submissions(pane)[before..].contains(&buffer);
    (
        result,
        pane.applied().join("+"),
        received,
        disposition(Some(&provider), message, std::time::Instant::now()),
        pane.alarm_count("busy_inject_unconfirmed"),
        queue_texts(shared, pane.channel).await.len(),
    )
}

/// Bodies of the enqueue rows in the pane's transcript, in order.
fn submissions(pane: &InjectPane) -> Vec<String> {
    let transcript = fs::read_to_string(pane.path(InjectPane::TRANSCRIPT)).unwrap();
    transcript
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| record["type"] == "queue-operation")
        .filter_map(|record| record["content"].as_str().map(str::to_string))
        .collect()
}

/// A TUI that ignores the first Enter of a folded paste takes it on one more Enter; one that
/// ignores both leaves the Discord message Unconfirmed with an alert, never Observed or resent.
#[tokio::test(flavor = "current_thread")]
async fn an_ignored_enter_is_finished_once_and_an_unreceived_paste_stays_unconfirmed_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let (once, always) = (7_510_001, 7_510_002);
    let registry = HealthRegistry::new();
    let shared = register_inject_runtime(&registry, &[once, always], Some(pool)).await;
    let mut observed = Vec::new();
    for (ch, ignored) in [(once, "1"), (always, "2")] {
        let mut pane = InjectPane::new(ch, "external");
        pane.stash("", false);
        pane.set("fold", "");
        let message = MessageId::new(ch + 100);
        let text = "첫 줄\n둘째 줄\n셋째 줄";
        observed.push(ignored_enter_case(&shared, &pane, message, text, ignored).await);
    }
    assert_eq!(observed, expected_ignored_enters("paste+Enter+Enter"));
}

/// The two outcomes an ignored-Enter pair must end in, with `keys` applied for the second input.
fn expected_ignored_enters(
    keys: &str,
) -> [(
    inject::InjectAttempt,
    String,
    bool,
    Option<crate::services::discord::inject_disposition::InjectionOutcome>,
    usize,
    usize,
); 2] {
    use crate::services::discord::inject_disposition::InjectionOutcome;
    let unconfirmed = inject::InjectAttempt::Unconfirmed {
        turn_id: None,
        detail: "not_observed",
    };
    [
        (
            inject::InjectAttempt::Injected { turn_id: None },
            keys.to_string(),
            true,
            Some(InjectionOutcome::Observed),
            0,
            0,
        ),
        (
            unconfirmed,
            keys.to_string(),
            false,
            Some(InjectionOutcome::Unconfirmed),
            1,
            0,
        ),
    ]
}

/// No earlier input's row (a frame extending B's, alone or behind a draft, or B's own body) is B's
/// receipt: B takes its finishing Enter, or stays Unconfirmed without one.
#[tokio::test(flavor = "current_thread")]
async fn an_earlier_drain_containing_the_frame_is_not_its_receipt_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let body = "첫 줄\n둘째 줄\n셋째 줄";
    let longer = format!("{body}\n추가 지시");
    let cases = [
        ("frame", longer.as_str(), "", true),
        ("behind a draft", longer.as_str(), "사람 초안\n", true),
        ("repeated", body, "", false),
    ];
    let channels: Vec<u64> = (0..cases.len() as u64 * 2).map(|i| 7_510_011 + i).collect();
    let registry = HealthRegistry::new();
    let shared = register_inject_runtime(&registry, &channels, Some(pool)).await;
    let mut observed = Vec::new();
    let mut expected = Vec::new();
    let mut channel = channels.iter();
    for (case, earlier, draft, drains) in cases {
        for ignored in ["1", "2"] {
            let ch = *channel.next().unwrap();
            let mut pane = InjectPane::new(ch, "external");
            pane.stash(draft, false);
            pane.set("fold", "");
            let first = discord_attempt(&shared, ch, MessageId::new(ch * 10), earlier).await;
            assert_eq!(
                first,
                inject::InjectAttempt::Injected { turn_id: None },
                "{case}"
            );
            if drains {
                // A's drain carries what A's Enter actually submitted, draft included.
                let submitted = submissions(&pane).pop().unwrap();
                assert!(
                    submitted.starts_with(draft) && submitted.contains(body),
                    "{case}"
                );
                let drain = serde_json::json!({"type": "attachment", "attachment": {
                    "type": "queued_command", "commandMode": "prompt",
                    "source_uuid": "command-a", "prompt": submitted}});
                pane.set("drain.rec", &format!("{drain}\n"));
                // It lands with B's first Enter, inside B's first confirm window.
                let transcript = pane.path(InjectPane::TRANSCRIPT).display().to_string();
                let land = format!(
                    r#"cat "$d/drain.rec" >> '{transcript}'; rm -f "$d/human.before-Enter""#
                );
                pane.set("human.before-Enter", &land);
            }
            let message = MessageId::new(ch * 10 + 1);
            let result = ignored_enter_case(&shared, &pane, message, body, ignored).await;
            observed.push((case, result));
        }
        let keys = "paste+Enter+paste+Enter+Enter";
        expected.extend(expected_ignored_enters(keys).map(|outcome| (case, outcome)));
    }
    assert_eq!(observed, expected);
}

#[test]
fn the_switch_opens_only_on_external_or_all() {
    assert_eq!(inject::INJECT_ENV, "ADK_BUSY_INJECT");
    #[rustfmt::skip]
    let cases = [(None, InjectMode::Off), (Some(""), InjectMode::Off), (Some("on"), InjectMode::Off),
        (Some("External"), InjectMode::Off), (Some("external"), InjectMode::External),
        (Some(" all\n"), InjectMode::All), (Some("off"), InjectMode::Off)];
    for (value, mode) in cases {
        assert_eq!(InjectMode::parse(value), mode, "{value:?}");
    }
}

/// Each schedule leaves earlier input ahead: queued, dequeued before its claim, claimed over the
/// row, or paused between the handback's claim release and its front requeue on a busy pane.
#[tokio::test(flavor = "current_thread")]
async fn input_queued_reserved_or_claimed_before_a_deliver_stays_ahead_of_it_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let channels = [6_245_401, 6_245_402, 6_245_403, 6_245_404];
    let registry = HealthRegistry::new();
    let shared = register_inject_runtime(&registry, &channels, Some(pool)).await;
    let provider = ProviderKind::Claude;
    let [requeued, reserved, claimed, released] = channels.map(|ch| InjectPane::new(ch, "all"));
    let earlier = |ch: u64| intake_state(ch, ch + 10, None);
    let requeue = crate::services::discord::mailbox_requeue_inflight_for_followup_retry;

    let channel = ChannelId::new(channels[0]);
    assert!(
        requeue(&shared, &provider, channel, &earlier(channels[0]))
            .await
            .enqueued
    );
    let after_requeue = deliver(&registry, channels[0]).await;

    let channel = ChannelId::new(channels[1]);
    let enqueue = crate::services::discord::mailbox_enqueue_intervention;
    let head = queued(channels[1] + 10);
    assert!(enqueue(&shared, &provider, channel, head).await.enqueued);
    let take = crate::services::discord::idle_queue_take_next_soft_if_ready;
    let taken = take(&shared, &provider, channel).await.into_intervention();
    let (_head, _, _lease) = taken.expect("dequeued head");
    let after_dequeue = deliver(&registry, channels[1]).await;

    let _held = claim(&shared, channels[2]).await;
    let while_claimed = deliver(&registry, channels[2]).await;

    let token = claim(&shared, channels[3]).await;
    let state = intake_state(channels[3], channels[3] + 10, Some(&token));
    let (reached, resume) = crate::services::discord::live_bridge::handback_gap::arm(channels[3]);
    let handback = tokio::spawn({
        let (shared, provider) = (shared.clone(), provider.clone());
        async move {
            let defer = crate::services::discord::live_bridge::defer_unstarted_turn;
            defer(&shared, &provider, &state, &token, true, "test_handback").await
        }
    });
    reached.notified().await;
    let after_release = deliver(&registry, channels[3]).await;
    resume.notify_one();
    assert!(handback.await.expect("handback"));

    let mut observed = Vec::new();
    for (pane, outcome) in [
        (&requeued, after_requeue),
        (&reserved, after_dequeue),
        (&claimed, while_claimed),
        (&released, after_release),
    ] {
        let queue = queue_texts(&shared, pane.channel).await.join(",");
        let (calls, keys) = (pane.tmux_calls(), pane.keys().len());
        observed.push(format!("{outcome} [{queue}] tmux={calls} keys={keys}"));
    }
    assert_eq!(
        observed,
        [
            "queued external_turn_active veto=queue_nonempty [earlier input,status?] tmux=0 keys=0",
            "queued external_turn_active veto=queue_nonempty [status?] tmux=0 keys=0",
            "queued turn_active veto=input_in_flight [status?] tmux=0 keys=0",
            "queued external_turn_active veto=transition_busy [earlier input,status?] tmux=0 keys=0",
        ]
    );
}

/// A short input renders flat rather than folded; the deliver still proves the drawn draft is
/// its own, enters it once and confirms it from the transcript.
#[tokio::test(flavor = "current_thread")]
async fn a_flat_paste_drawn_with_its_indent_is_injected_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let inputs = [
        (
            6_687_001,
            "응답에 정확히 한 줄로 [E2E:PR1:pb1-c-s5d-pr1-074645] 만 출력해줘.",
        ),
        (6_687_002, "first line\n   indented second"),
    ];
    let registry = HealthRegistry::new();
    let channels = inputs.map(|(ch, _)| ch);
    let shared = register_inject_runtime(&registry, &channels, Some(pool)).await;
    let mut observed = Vec::new();
    for (ch, text) in inputs {
        let pane = InjectPane::new(ch, "all");
        pane.draw_paste(None);
        let outcome = deliver_text(&registry, ch, text).await;
        let queue = queue_texts(&shared, ch).await.join(",");
        let (keys, seen) = (pane.keys().join("+"), pane.transcript_recorded_the_paste());
        observed.push(format!("{outcome} keys={keys} seen={seen} [{queue}]"));
    }
    let injected = "Ok(Injected { turn_id: None }) keys=paste-buffer+send-keys seen=true []";
    assert_eq!(observed, [injected; 2]);
}

/// A pasted `─` or `❯` row the composer reader would misread, a pane of unknown size, and a resize
/// after the prediction each hand the input back unpasted.
#[tokio::test(flavor = "current_thread")]
async fn a_paste_with_unknown_rendering_still_sends_enter_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let x = |n: usize| "x".repeat(n);
    let cases = [
        (6_687_021, "line\n─".to_string(), None),
        (6_687_022, "line\n───".to_string(), None),
        (6_687_023, "line\n❯ hello".to_string(), None),
        (6_687_024, "status?".to_string(), Some(("size", ""))),
        (6_687_025, x(77), Some(("live", "79,24"))),
    ];
    let handed_back =
        "Ok(Injected { turn_id: None }) keys=paste-buffer+send-keys seen=true queued=0";
    let expected: Vec<_> = cases
        .iter()
        .map(|case| format!("{}: {handed_back}", case.1))
        .collect();
    let registry = HealthRegistry::new();
    let channels = cases.each_ref().map(|case| case.0);
    let shared = register_inject_runtime(&registry, &channels, Some(pool)).await;
    // The 79-column rows Claude would draw, so a paste the guard let through is not owned.
    let resized = [format!("  {}", x(33))];
    let mut observed = Vec::new();
    for (ch, text, file) in cases {
        let pane = InjectPane::new(ch, "all");
        pane.draw_paste(
            file.is_some_and(|(name, _)| name == "live")
                .then_some(&resized[..]),
        );
        if file.is_some_and(|(name, _)| name == "live") {
            pane.set(
                "draw.first",
                &format!("❯\u{00a0}[User: imessage:200 (ID: 200)] {}\n", x(44)),
            );
        }
        if let Some((name, value)) = file {
            pane.set(name, value);
        }
        let outcome = deliver_text(&registry, ch, &text).await;
        let queue = queue_texts(&shared, ch).await.len();
        let (keys, seen) = (pane.keys().join("+"), pane.transcript_recorded_the_paste());
        observed.push(format!(
            "{text}: {outcome} keys={keys} seen={seen} queued={queue}"
        ));
    }
    assert_eq!(observed, expected);
}

/// A row stamped with another runtime stops the attempt before the session-transition guard
/// or any pane I/O: a held transition does not turn it into `transition_busy`.
#[tokio::test(flavor = "current_thread")]
async fn a_session_of_another_runtime_stops_before_the_transition_and_the_pane() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let ch = 6_245_802;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let pane = InjectPane::new(ch, "all");
    let load = crate::services::discord::inflight::load_inflight_state_read_only;
    let mut row = load(&ProviderKind::Claude, ch).expect("seeded row");
    row.runtime_kind = Some(RuntimeHandoffKind::LegacyTmuxWrapper);
    crate::services::discord::inflight::save_inflight_state(&row).expect("stamped row");
    let transition = shared.session_transition_locks.lock(ChannelId::new(ch));
    let _held = transition.try_lock_owned().expect("transition free");
    let request = HumanInputRequest {
        channel_id: ChannelId::new(ch),
        provider: ProviderKind::Claude,
        text: "status?".to_string(),
        author_id: 200,
        source: "imessage".to_string(),
        metadata: None,
        channel_name_hint: None,
    };
    let outcome = inject::attempt(&shared, &request, inject::Origin::External).await;
    let refused = inject::InjectAttempt::NotSent("session_unresolved");
    assert_eq!((outcome, pane.tmux_calls()), (refused, 0));
}

/// Holds `sessions` so a host lookup parks until the returned transaction ends.
async fn lock_sessions(pool: &sqlx::PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE sessions IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    lock
}

/// Whether a query on `sessions` waits behind the test's table lock.
async fn lookup_waiting(pool: &sqlx::PgPool) -> bool {
    let waiting = async {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
             AND wait_event_type = 'Lock' AND query ILIKE '%sessions%')",
        )
        .fetch_one(pool)
        .await
        .unwrap()
    };
    waiting.await
}

/// Waits until a query on `sessions` queues behind the test's table lock.
async fn lookup_parked(pool: &sqlx::PgPool) {
    let parked = async {
        while !lookup_waiting(pool).await {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), parked)
        .await
        .expect("host lookup parked");
}

/// After the host lookup, a pane rebound to another transcript vetoes the paste, and input queued
/// while the last name lookup waits still goes first: no await is left after the final reads.
#[tokio::test(flavor = "current_thread")]
async fn a_rebound_transcript_or_input_queued_during_the_last_lookups_vetoes_the_paste_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let channels = [6_245_511, 6_245_512];
    let registry = HealthRegistry::new();
    let shared = register_inject_runtime(&registry, &channels, Some(pool.clone())).await;
    let mut observed = Vec::new();
    for (index, ch) in channels.into_iter().enumerate() {
        let pane = InjectPane::new(ch, "all");
        let lock = lock_sessions(&pool).await;
        let input = deliver(&registry, ch);
        tokio::pin!(input);
        tokio::select! {
            outcome = &mut input => panic!("deliver finished before its host lookup: {outcome}"),
            () = lookup_parked(&pool) => {}
        }
        let core = if index == 0 {
            let mut binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(
                &pane.session(),
            )
            .expect("pane binding");
            binding.output_path = pane.path("replaced.jsonl").display().to_string();
            let register = crate::services::tui_prompt_dedupe::register_tmux_runtime_binding;
            register(&pane.session(), binding);
            lock.rollback().await.unwrap();
            None
        } else {
            let core = shared.core.lock().await;
            let reached = test_hook::final_lookup_signal(ch);
            lock.rollback().await.unwrap();
            let at_lookup =
                tokio::time::timeout(std::time::Duration::from_secs(10), reached.notified());
            tokio::select! {
                outcome = &mut input => panic!("deliver finished past a held name lookup: {outcome}"),
                reached = at_lookup => reached.expect("resolve reached its final name lookup"),
            }
            let enqueue = crate::services::discord::mailbox_enqueue_intervention;
            let channel = ChannelId::new(ch);
            let earlier = enqueue(&shared, &ProviderKind::Claude, channel, queued(ch + 10));
            let earlier = tokio::time::timeout(std::time::Duration::from_secs(10), earlier);
            assert!(earlier.await.expect("enqueue needs no core lock").enqueued);
            Some(core)
        };
        drop(core);
        let outcome = input.await;
        let queue = queue_texts(&shared, ch).await.join(",");
        observed.push(format!("{outcome} keys={} [{queue}]", pane.keys().len()));
    }
    assert_eq!(
        observed,
        [
            "queued external_turn_active veto=session_unresolved keys=0 [status?]",
            "queued external_turn_active veto=queue_nonempty keys=0 [earlier input,status?]",
        ]
    );
}

/// A cancelled request leaves its paste running: the transition stays held until the effect ends,
/// and the unconfirmed alert is still recorded.
#[tokio::test(flavor = "current_thread")]
async fn a_cancelled_request_keeps_the_transition_and_its_alert_until_the_paste_ends_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let ch = 6_245_601;
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&registry, &[ch], Some(pool)).await;
    let pane = InjectPane::new(ch, "external");
    pane.set("gate", "");
    pane.set("fail_paste", "");
    let request = tokio::spawn({
        let registry = registry.clone();
        async move { deliver(&registry, ch).await }
    });
    let at_gate = async {
        while !pane.path("at_gate").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), at_gate)
        .await
        .expect("paste reached the scripted tmux");
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    let held = |shared: &SharedData| {
        shared
            .session_transition_locks
            .lock(ChannelId::new(ch))
            .try_lock_owned()
            .is_err()
    };
    let held_while_pasting = held(&shared);
    pane.set("go", "");
    let released = async {
        while held(&shared) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    let released = tokio::time::timeout(std::time::Duration::from_secs(10), released)
        .await
        .is_ok();
    let alerted = crate::services::observability::events::recent(10_000)
        .iter()
        .any(|event| {
            event.event_type == "busy_inject_unconfirmed"
                && event.channel_id == Some(ch)
                && event.payload["detail"] == "paste_failed"
        });
    let queue = queue_texts(&shared, ch).await;
    assert_eq!(
        (held_while_pasting, released, alerted, queue.len()),
        (true, true, true, 0)
    );
}

impl InjectPane {
    /// A menu above the composer, so the paste is vetoed as `modal` before any key. It replaces
    /// any screen an earlier paste drew.
    pub(crate) fn menu(&self) {
        let menu = "Do you want to proceed?\n❯ 1. Yes\n  2. No\nEnter to select · Esc to cancel";
        let pane = format!("{menu}\n{BORDER}\n❯\u{00a0}\n{BORDER}\n{FOOTER}");
        self.set("cap.before", &pane);
        let _ = fs::remove_file(self.path("pasted"));
    }

    /// A pane whose turn has ended; with an ended transcript the paste is vetoed as `not_busy`.
    pub(crate) fn idle(&self) {
        let pane = format!("⏺ Done.\n\n{BORDER}\n❯\u{00a0}\n{BORDER}\n{FOOTER}");
        self.set("cap.before", &pane);
    }
}

/// Starts a delivery and returns once it holds its reservation, parked at the first pane capture.
async fn deliver_parked(
    registry: &Arc<HealthRegistry>,
    pane: &InjectPane,
) -> tokio::task::JoinHandle<String> {
    pane.set("hold", "");
    let (registry, ch) = (registry.clone(), pane.channel);
    let request = tokio::spawn(async move { deliver(&registry, ch).await });
    let parked = async {
        while !pane.path("at_hold").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), parked)
        .await
        .expect("delivery reached its first pane capture");
    request
}

/// Input sent while a delivery holds its reservation, as Discord intake would queue it.
pub(crate) async fn send_meanwhile(
    shared: &Arc<SharedData>,
    channel: u64,
    message: u64,
    text: &str,
) {
    let mut item = queued(message);
    item.text = text.to_string();
    let enqueue = crate::services::discord::mailbox_enqueue_intervention;
    let channel = ChannelId::new(channel);
    let sent = enqueue(shared, &ProviderKind::Claude, channel, item).await;
    assert!(sent.enqueued, "{:?}", sent.refusal_reason);
}

#[tokio::test(flavor = "current_thread")]
async fn waiting_input_clear_audits_a_named_v1_handback_after_a_paste_veto_pg() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_849_848;
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
    let _ = shared.http.cached_bot_token.set("Bot test-token".into());
    let pane = InjectPane::new(channel, "external");
    pane.menu();
    pane.set("hold", "");
    let message = MessageId::new(1_000_000_000_000_849_748);
    let provider = ProviderKind::Claude;
    let guard = crate::services::discord::inject_disposition::claim_source(
        &provider,
        message,
        std::time::Instant::now(),
    )
    .unwrap();
    let mut entry = queued(message.get());
    entry.author_id = UserId::new(200);
    entry.text = "cancel this before the paste".into();
    let request = HumanInputRequest {
        channel_id: ChannelId::new(channel),
        provider,
        text: entry.text.clone(),
        author_id: 200,
        source: "discord".into(),
        metadata: None,
        channel_name_hint: None,
    };
    let origin = inject::Origin::Discord {
        message,
        handback: Box::new((entry, format!("discord:{channel}:{message}"))),
        guard,
        name: "fixture".into(),
    };
    let delivery = tokio::spawn({
        let shared = shared.clone();
        async move { inject::attempt(&shared, &request, origin).await }
    });
    let parked = async {
        while !pane.path("at_hold").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), parked)
        .await
        .unwrap();

    let app =
        crate::server::routes::herdr_terminate_test_app(None, Some(registry), Some(pool.clone()));
    let peer = "127.0.0.1:1".parse::<std::net::SocketAddr>().unwrap();
    let cancel = Request::post(format!("/channels/{channel}/queued-inputs/cancel"))
        .extension(axum::extract::ConnectInfo(peer))
        .body(Body::empty())
        .unwrap();
    let reply = app.oneshot(cancel).await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    pane.set("go", "");
    let result = delivery.await.unwrap();
    assert!(
        matches!(result, inject::InjectAttempt::HandedBack { .. }),
        "{result:?}"
    );
    assert!(queue_texts(&shared, channel).await.is_empty());
    assert!(pane.keys().is_empty());
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT message_id FROM relay_dead_letter
         WHERE channel_id = $1 AND kind = 'cancel_queue_discard'",
    )
    .bind(channel.to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows, [message.get().to_string()]);
    assert!(shared.turn_view_reconciler.ops().iter().any(|op| {
        op.target.channel_id == ChannelId::new(channel)
            && op.target.message_id == message
            && op.add
            && op.emoji == '🚫'
    }));
    pool.close().await;
    db.drop().await;
}

/// A paste vetoed after the reservation hands the input back ahead of input sent meanwhile,
/// also when the first handback write does not land; nothing reaches the pane.
#[tokio::test(flavor = "current_thread")]
async fn a_vetoed_paste_hands_the_input_back_ahead_of_input_sent_after_its_reservation_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let ch = 6_845_201;
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&registry, &[ch], Some(pool)).await;
    let pane = InjectPane::new(ch, "all");
    pane.menu();
    let request = deliver_parked(&registry, &pane).await;
    send_meanwhile(&shared, ch, ch + 10, "earlier input").await;
    let support = crate::services::turn_orchestrator::test_support::fail_queue_saves;
    support(ChannelId::new(ch), 1);
    pane.set("go", "");
    let outcome = request.await.expect("delivery");
    let faults = crate::services::turn_orchestrator::test_support::queue_save_faults;
    let left = faults(ChannelId::new(ch), true);
    let queue = queue_texts(&shared, ch).await.join(",");
    let keys = pane.keys().len();
    assert_eq!(
        format!("{outcome} [{queue}] keys={keys} faults_left={left}"),
        "queued handed_back veto=modal [status?,earlier input] keys=0 faults_left=0"
    );
}

/// Four unwritten handback attempts refuse the delivery, and the input is not requeued on its own;
/// redelivered once the queue writes again, it is new input behind what was sent meanwhile.
#[tokio::test(flavor = "current_thread")]
async fn a_handback_that_never_lands_refuses_the_delivery_and_keeps_no_place_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let ch = 6_845_211;
    let channel = ChannelId::new(ch);
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&registry, &[ch], Some(pool)).await;
    let pane = InjectPane::new(ch, "all");
    pane.menu();
    let request = deliver_parked(&registry, &pane).await;
    send_meanwhile(&shared, ch, ch + 10, "earlier input").await;
    let support = crate::services::turn_orchestrator::test_support::fail_queue_saves;
    support(channel, 5);
    pane.set("go", "");
    let outcome = request.await.expect("delivery");
    let faults = crate::services::turn_orchestrator::test_support::queue_save_faults;
    let left = faults(channel, true);
    let abandons = crate::services::turn_orchestrator::test_support::injection_abandons(channel);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let unrecovered = queue_texts(&shared, ch).await.join(",");
    let again = deliver(&registry, ch).await;
    let queue = queue_texts(&shared, ch).await.join(",");
    assert_eq!(
        [
            format!("{outcome} faults_left={left} abandons={abandons} [{unrecovered}]"),
            format!("{again} [{queue}] keys={}", pane.keys().len()),
        ],
        [
            "Err(QueueRefused(\"handback_persistence\")) faults_left=1 abandons=1 [earlier input]",
            "queued external_turn_active veto=queue_nonempty [earlier input,status?] keys=0",
        ]
    );
}

/// A caller cancelled after the reservation leaves the rest to the owner: with the holding turn
/// over and the paste vetoed, the input lands at the queue front and the drain is kicked.
#[tokio::test(flavor = "current_thread")]
async fn a_cancelled_caller_leaves_the_handback_and_its_kick_to_the_owner_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let ch = 6_845_221;
    let channel = ChannelId::new(ch);
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&registry, &[ch], Some(pool)).await;
    let pane = InjectPane::new(ch, "all");
    let kicks = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = kicks.clone();
    let hook = crate::services::discord::queue_io::set_idle_queue_kick_hook_for_tests;
    let _hook = hook(Arc::new(move |_, _, kicked, reason| {
        let seen = seen.clone();
        Box::pin(async move {
            if kicked != channel {
                return None;
            }
            seen.lock().unwrap().push(reason);
            Some(Default::default())
        })
    }));
    claim_kinded(&shared, ch, ActiveTurnKind::Background).await;
    let request = deliver_parked(&registry, &pane).await;
    shared.mailboxes.handle(channel).hard_stop().await;
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    pane.idle();
    pane.set(
        InjectPane::TRANSCRIPT,
        &format!("{BUSY_TURN}{{\"type\":\"result\",\"subtype\":\"success\"}}\n"),
    );
    pane.set("go", "");
    let kicked = async {
        while kicks.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    let kicked = tokio::time::timeout(std::time::Duration::from_secs(10), kicked)
        .await
        .is_ok();
    let queue = queue_texts(&shared, ch).await.join(",");
    let reasons = kicks.lock().unwrap().clone();
    assert_eq!(
        format!(
            "kicked={kicked} {reasons:?} [{queue}] keys={}",
            pane.keys().len()
        ),
        "kicked=true [\"post_enqueue_idle_snapshot\"] [status?] keys=0"
    );
}

/// A handback onto a full queue evicts the newest entry once, and the owner dead-letters that
/// overflow through the shared queue-exit feedback.
#[tokio::test(flavor = "current_thread")]
async fn a_handback_onto_a_full_queue_records_its_one_overflow_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let ch = 6_845_231;
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&registry, &[ch], Some(pool.clone())).await;
    let pane = InjectPane::new(ch, "all");
    pane.menu();
    let request = deliver_parked(&registry, &pane).await;
    let cap = crate::services::turn_orchestrator::MAX_INTERVENTIONS_PER_CHANNEL as u64;
    for n in 1..=cap {
        send_meanwhile(&shared, ch, ch + 100 + n, &format!("sent {n}")).await;
    }
    pane.set("go", "");
    let outcome = request.await.expect("delivery");
    let kind = crate::db::relay_dead_letter::KIND_QUEUE_OVERFLOW;
    let claim = crate::db::relay_dead_letter::claim_pending_redeliveries;
    let recorded = async {
        loop {
            let rows = claim(&pool, kind, 0, 3_600, 10)
                .await
                .expect("dead letters");
            if !rows.is_empty() {
                break rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    let rows = tokio::time::timeout(std::time::Duration::from_secs(10), recorded)
        .await
        .expect("the overflow was dead-lettered");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let more = claim(&pool, kind, 0, 3_600, 10)
        .await
        .expect("dead letters");
    let evicted: Vec<_> = rows.iter().map(|row| row.message_id.clone()).collect();
    let queue = queue_texts(&shared, ch).await;
    assert_eq!(
        format!(
            "{outcome} evicted={evicted:?} more={} len={} first={} last={}",
            more.len(),
            queue.len(),
            queue[0],
            queue[queue.len() - 1]
        ),
        format!(
            "queued handed_back veto=modal evicted=[Some(\"{}\")] more=0 len={cap} first=status? last=sent {}",
            ch + 100 + cap,
            cap - 1
        )
    );
}

/// Input a mailbox has not loaded from disk yet still goes first: the deliver reserves nothing and
/// never reaches the pane.
#[tokio::test(flavor = "current_thread")]
async fn input_left_on_disk_for_an_unloaded_mailbox_stays_ahead_of_a_deliver_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let ch = 6_845_271;
    let channel = ChannelId::new(ch);
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&registry, &[ch], Some(pool)).await;
    let pane = InjectPane::new(ch, "all");
    let provider = ProviderKind::Claude;
    let persistence =
        crate::services::discord::queue_persistence_context(&shared, &provider, channel);
    let earlier = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
    let written = earlier
        .handle(channel)
        .enqueue(queued(ch + 10), persistence)
        .await;
    assert!(written.enqueued);
    let outcome = deliver(&registry, ch).await;
    let queue = queue_texts(&shared, ch).await.join(",");
    assert_eq!(
        format!(
            "{outcome} [{queue}] tmux={} keys={}",
            pane.tmux_calls(),
            pane.keys().len()
        ),
        "queued external_turn_active veto=queue_nonempty [earlier input,status?] tmux=0 keys=0"
    );
}

/// Delivers `secret-6484 body` to `channel` through the real entry and returns its result with
/// every INFO line logged meanwhile.
async fn deliver_logged(
    registry: &HealthRegistry,
    channel: u64,
) -> (Result<HumanInputDelivery, HumanInputError>, String) {
    let request = HumanInputRequest {
        channel_id: ChannelId::new(channel),
        provider: ProviderKind::Claude,
        text: "secret-6484 body".to_string(),
        author_id: 200,
        source: "imessage".to_string(),
        metadata: Some(serde_json::json!({"human_input": {"origin_id": "origin-6484"}})),
        channel_name_hint: None,
    };
    let sink = LogSink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .without_time()
        .with_writer(move || writer.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let guard = tracing::subscriber::set_default(subscriber);
    let delivered = deliver_human_input(registry, request).await;
    drop(guard);
    let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert!(!logs.contains("secret-6484"), "input text leaked: {logs}");
    (delivered, logs)
}

fn delivery_line(logs: &str) -> &str {
    let lines: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("human_input_delivery"))
        .collect();
    assert_eq!(lines.len(), 1, "{logs}");
    lines[0]
}

/// The delivery result log carries the veto beside the queue reason, the caller's ids and the
/// attempt flag, and none of the input text.
#[tokio::test(flavor = "current_thread")]
async fn a_vetoed_delivery_logs_its_veto_and_ids_without_the_text() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let ch = 6_484_301;
    let registry = HealthRegistry::new();
    register_inject_runtime(&registry, &[ch], None).await;
    let pane = InjectPane::new(ch, "all");
    let ended = format!("{BUSY_TURN}{{\"type\":\"result\",\"subtype\":\"success\"}}\n");
    pane.set(InjectPane::TRANSCRIPT, &ended);
    let (delivered, logs) = deliver_logged(&registry, ch).await;

    let Ok(HumanInputDelivery::Queued {
        turn_id,
        reason,
        inject_veto,
    }) = delivered
    else {
        panic!("expected a vetoed queue: {delivered:?}");
    };
    assert_eq!(
        (reason.as_str(), inject_veto.as_deref()),
        ("external_turn_active", Some("not_busy"))
    );
    let line = delivery_line(&logs);
    for field in [
        format!("turn_id=\"{turn_id}\""),
        "source=\"imessage\"".to_string(),
        "origin_id=\"origin-6484\"".to_string(),
        "outcome=\"queued\"".to_string(),
        "reason=\"external_turn_active\"".to_string(),
        "inject_veto=\"not_busy\"".to_string(),
        "inject_attempted=true".to_string(),
    ] {
        assert!(line.contains(&field), "missing {field}: {line}");
    }
}

#[path = "inject/turn_mode_reading_tests.rs"]
mod turn_mode_reading;
