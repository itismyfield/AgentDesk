use super::*;
#[cfg(unix)]
use crate::domain::provider::ProviderKind;
use crate::services::chat::a2ui::OPENUI;

pub(super) async fn resume(
    pool: &PgPool,
    http: Option<&Arc<Http>>,
    token: &str,
    cache: &RuntimeHttpCache,
    ready: impl Fn(ChannelId) -> bool,
) -> Result<bool, Error> {
    use crate::services::chat::{messenger::DISCORD_MESSENGER, state::test_rest};
    let delivery = receipt::deliver(pool, cache, |_| DISCORD_MESSENGER, token, ready);
    let mut delivery = std::pin::pin!(delivery);
    std::future::poll_fn(|cx| {
        let _rest = http.map(|http| test_rest::install(http.clone()));
        delivery.as_mut().poll(cx)
    })
    .await
}

pub(super) fn sample() -> Surface {
    Surface::publication(&json!({"version":"1.0","createSurface":{
        "surfaceId":"report","catalogId":OPENUI,"oneShot":false,"dataModel":{"selected":[]},
        "components":[
            {"id":"root","component":"Card","accent_color":123,"children":["h","f","ctx","inner","table","a","b","s"]},
            {"id":"h","component":"Header","text":"Title","separator":true},
            {"id":"f","component":"Fields","fields":[{"label":"Key","value":"Value"}]},
            {"id":"ctx","component":"Context","text":"details"},
            {"id":"inner","component":"Card","title":"Summary","children":["l"]},
            {"id":"l","component":"List","items":["first",{"text":"second","action":"item"}]},
            {"id":"table","component":"Table","headers":["ID","name"],"rows":[["one","A"]]},
            {"id":"a","component":"Button","child":"la","action":{"event":{"name":"a"}}},
            {"id":"b","component":"Button","child":"lb","action":{"event":{"name":"b"}}},
            {"id":"item","component":"Button","child":"li","oneShot":true,"action":{"event":{"name":"item"}}},
            {"id":"la","component":"Text","text":"A"},{"id":"lb","component":"Text","text":"B"},{"id":"li","component":"Text","text":"Choose"},
            {"id":"s","component":"Select","submitOnSelect":true,"options":[{"label":"Yes","value":"Y"}],"value":{"@path":"/selected"}}
        ]}})).unwrap()
}

pub(super) fn message() -> Value {
    json!({"id":"8","channel_id":"42","author":{"id":"99","username":"u","discriminator":"0"},
                "content":"","timestamp":"2026-07-26T00:00:00.000000+00:00","edited_timestamp":null,
                "tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],"attachments":[],
                "embeds":[],"pinned":false,"type":0})
}

#[cfg(unix)]
pub async fn pressed(pool: &PgPool, provider: &str, channel: u64, parent: u64) -> Value {
    let token = uuid::Uuid::new_v4().simple().to_string();
    let at = (channel, (parent != channel).then_some(parent), 8);
    publish_sample(pool, &token, at, ("agent", provider)).await;
    press(pool, provider, channel, &token, 0).await;
    pending_payload(pool, &token).await
}

#[cfg(unix)]
pub async fn pending_continuation(pool: &PgPool, channel: u64, message: u64) -> Value {
    use crate::services::turn_summary_line::{Footer, Outcome, render};

    let token = continuation_token(message);
    let notice = render(Outcome::ModelUnavailable, Footer::default());
    let by = By::Auto {
        user: 200,
        input: message - 1,
        session: token.clone(),
        notice: notice.clone(),
    };
    let accepted = receipt::accept_continuation(pool, channel.into(), message.into(), by)
        .await
        .unwrap();
    assert!(matches!(accepted, Receipt::Recorded(own) if own == token));
    let card = pending_payload(pool, &token).await;
    assert_eq!(card["notice"], notice);
    assert_eq!(card["text"], "이어서 진행해 주세요.");
    card
}

#[cfg(unix)]
pub async fn continuation_edit(pool: &PgPool, channel: u64, message: u64) -> Value {
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;

    let discord = MockDiscord::start().await;
    let token = continuation_token(message);
    assert!(
        resume(
            pool,
            Some(&discord.http),
            &token,
            &RuntimeHttpCache::default(),
            |_| true,
        )
        .await
        .unwrap()
    );
    let [request]: [String; 1] = discord.every_write().try_into().unwrap();
    let mut parts = request.splitn(3, ' ');
    assert_eq!(parts.next(), Some("PATCH"));
    assert!(
        parts
            .next()
            .unwrap()
            .ends_with(&format!("/channels/{channel}/messages/{message}"))
    );
    serde_json::from_str(parts.next().unwrap()).unwrap()
}

#[cfg(unix)]
async fn publish_sample(
    pool: &PgPool,
    token: &str,
    at: (u64, Option<u64>, u64),
    agent: (&str, &str),
) {
    let mut snapshot = sample().snapshot();
    snapshot["createSurface"]["oneShot"] = json!(true);
    assert!(
        cards::publish(pool, token, at, agent, snapshot)
            .await
            .unwrap()
    );
}

#[cfg(unix)]
async fn pending_payload(pool: &PgPool, token: &str) -> Value {
    sqlx::query_scalar("SELECT pending_payload FROM discord_chat_cards WHERE card_token=$1")
        .bind(token)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[cfg(unix)]
pub async fn press_again(pool: &PgPool, provider: &str, channel: u64, token: &str) {
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    let discord = MockDiscord::start().await;
    resume(
        pool,
        Some(&discord.http),
        token,
        &RuntimeHttpCache::default(),
        |_| true,
    )
    .await
    .unwrap();
    let revision =
        sqlx::query_scalar("SELECT displayed_revision FROM discord_chat_cards WHERE card_token=$1")
            .bind(token)
            .fetch_one(pool)
            .await
            .unwrap();
    press(pool, provider, channel, token, revision).await;
}

#[cfg(unix)]
async fn press(pool: &PgPool, provider: &str, channel: u64, token: &str, revision: i64) {
    let mut button = click(token, revision, 0);
    button.channel_id = poise::serenity_prelude::ChannelId::new(channel);
    button.user.id = 200.into();
    assert!(
        accept(pool, &button, provider, None, |_, _| true)
            .await
            .unwrap()
            .is_some()
    );
}

pub async fn press_button(http: &Arc<Http>, i: &ComponentInteraction, data: &Data) -> bool {
    select(http, i, data).await.unwrap()
}

pub fn answer_token(message: u64) -> String {
    receipt::answer_token(message)
}

pub async fn discord_press(
    pool: &PgPool,
    provider: &str,
    (channel, message, user): (u64, u64, &str),
    (token, revision, index): (&str, i64, usize),
) -> bool {
    let mut button = click(token, revision, index);
    button.channel_id = poise::serenity_prelude::ChannelId::new(channel);
    button.message.id = poise::serenity_prelude::MessageId::new(message);
    button.user.id = user.parse().unwrap();
    let pressed = accept(pool, &button, provider, None, |_, _| true).await;
    pressed.unwrap().is_some()
}

#[cfg(unix)]
pub fn permission_prompt(command: &str) -> Value {
    use crate::services::chat::questions::prompt::{Answer, Prompt};
    let mut prompt = Prompt {
        title: "Claude 권한 요청".into(),
        choices: vec![Answer::AllowOnce, Answer::Deny],
        ..Default::default()
    };
    prompt.show_permission("작업 폴더 · /work\n".into(), command.into());
    json!(prompt)
}

#[cfg(unix)]
pub async fn choose(
    shared: &Arc<SharedData>,
    custom_id: &str,
    (guild, channel, message, user): (u64, u64, u64, u64),
) -> bool {
    let mut press = click("choice", 0, 0);
    press.data.custom_id = custom_id.into();
    press.guild_id = Some(guild.into());
    press.channel_id = channel.into();
    press.message.id = message.into();
    press.message.channel_id = channel.into();
    press.message.author.bot = true;
    press.user.id = user.into();
    let (pool, access) = (
        shared.pg_pool.as_ref().unwrap(),
        shared.choice_access(crate::domain::ids::ChannelId::new(channel)),
    );
    let taken =
        crate::services::chat::session_choice::click(pool, access, &press, &shared.provider);
    taken.await.unwrap().is_some()
}

#[cfg(unix)]
pub async fn queued_after_refusal(
    pool: &PgPool,
    provider: ProviderKind,
    card: &str,
) -> Vec<String> {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::questions::record::Row;
    use crate::services::chat::queue::input_owner::ingress::adopt;
    use crate::services::provider::CancelToken;

    let (nonce, _) = card.rsplit_once('-').unwrap();
    let card = Row::load(pool, nonce).await.unwrap().unwrap().card;
    let channel = ChannelId::new(card.channel);
    let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    shared.settings.write().await.owner_user_id = Some(77);
    adopt(&shared, &provider, channel).await.unwrap();
    let mailbox = shared.mailbox(channel);
    let (running, message) = (Arc::new(CancelToken::new()), MessageId::new(401));
    let started = mailbox.try_start_turn(running, UserId::new(77), message);
    assert!(started.await);
    shared.resume_unanswered(pool, &card).await.unwrap();
    let queued = mailbox.v2_request(|slot| {
        let items = slot.iter().flat_map(|owner| &owner.snapshot.items);
        Ok(items.map(|item| item.text.clone()).collect())
    });
    queued.await.unwrap()
}

pub fn click(token: &str, revision: i64, index: usize) -> ComponentInteraction {
    serde_json::from_value(json!({
        "id":"9001","application_id":"99","type":3,
        "data":{"custom_id":format!("a2c:{token}:{revision}:{index}"),"component_type":2},
        "channel_id":"42","user":{"id":"9","username":"owner","discriminator":null},
        "token":"t","version":1,"locale":"ko","entitlements":[],
        "authorizing_integration_owners":{},"attachment_size_limit":1,"message":message()
    }))
    .unwrap()
}

#[cfg(unix)]
pub const AGY_MODELS: &str = r#"
>
────────────────────────────────────────
Switch Model

  Search:
          ────────────────────

> Gemini Neon       (current)
  Gemini Carbon
  Gemini Helium
  Gemini Hydrogen
  Orchestrator
  Claude Opus 5.5
  Claude Sonnet 5.5

  Effort  ◂      ●━━━━━━━━━━◉──────────○──────────○      ▸
                low      medium      high       xhigh
            Balanced speed and reasoning quality for most tasks

Keyboard: ↑/↓ navigate  ←/→ effort  enter select  esc go back

                                                              auto · Gemini Neon · medium"#;

#[cfg(unix)]
pub use desk::*;

#[cfg(unix)]
#[path = "fixtures/desk"]
mod desk {
    use super::*;
    use crate::services::chat::{
        adk_session, discord_fixture::make_shared_data_for_tests_with_storage, session_choice,
        watch,
    };
    use crate::services::session_host::registry::session_core_rig_tests::CoreSession;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use axum::{
        Json,
        http::{Method, Uri},
    };
    use std::sync::Mutex;
    use tokio::sync::Notify;

    #[derive(Default)]
    pub struct Reply {
        pub patch: Option<Code>,
        pub patches: tokio::sync::watch::Sender<usize>,
        pub archive_after_read: Option<Arc<Notify>>,
        pub archived: bool,
        pub hold: Option<(Arc<Notify>, Arc<Notify>)>,
        pub upload: Option<(u64, String, Value)>,
        pub refuse_upload: bool,
        pub cut_upload: bool,
        pub cut_body: bool,
    }

    fn attachment(card: &Value, size: usize) -> Value {
        let mut components = card["components"].clone();
        for part in components[0]["components"].as_array_mut().unwrap() {
            if part["type"] == 13 && part["file"]["url"] == "attachment://command.txt" {
                *part = json!({"type":13,"name":"command.txt","size":size,"file":{
                    "attachment_id":"501","content_type":"text/plain",
                    "url":"https://cdn.discordapp.com/attachments/42/501/command.txt"}});
            }
        }
        components
    }

    pub struct Desk<'a> {
        pub rig: watch::activity::unbound::live::fixture_tests::Rig,
        pub core: &'a crate::services::session_host::registry::session_core_rig_tests::FakeCore,
        pub nonce: String,
        pub owner: crate::db::dispatched_sessions::hosted_execution::HostedOwner,
        pub(in crate::services::chat::button_cards) sent: Sent,
        pub discord: Arc<Mutex<Reply>>,
        pub keyed: Arc<Notify>,
        pub(in crate::services::chat::button_cards) serving: tokio::task::JoinHandle<()>,
    }

    pub fn with_desk(
        kind: crate::services::session_host::HostKind,
        (id, parent): (u64, Option<u64>),
        pending: bool,
        check: impl AsyncFnOnce(&mut Desk<'_>),
    ) {
        provider_desk(None, kind, (id, parent), pending, check)
    }

    pub fn with_registered_desk(
        kind: crate::services::session_host::HostKind,
        id: u64,
        check: impl AsyncFnOnce(&mut Desk<'_>),
    ) {
        provider_desk(Some(ProviderKind::Claude), kind, (id, None), false, check)
    }

    pub(in crate::services::chat::button_cards) fn provider_desk(
        registered: Option<ProviderKind>,
        kind: crate::services::session_host::HostKind,
        (id, parent): (u64, Option<u64>),
        pending: bool,
        check: impl AsyncFnOnce(&mut Desk<'_>),
    ) {
        run_desk(registered, kind, (id, parent), pending, false, check)
    }

    #[cfg(unix)]
    pub fn with_silent_desk(
        kind: crate::services::session_host::HostKind,
        id: u64,
        check: impl AsyncFnOnce(&mut Desk<'_>),
    ) {
        run_desk(None, kind, (id, Some(id + 10)), true, true, check)
    }

    fn run_desk(
        registered: Option<ProviderKind>,
        kind: crate::services::session_host::HostKind,
        (id, parent): (u64, Option<u64>),
        pending: bool,
        silent: bool,
        check: impl AsyncFnOnce(&mut Desk<'_>),
    ) {
        use crate::config::session_hosts::force_config_for_test;
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedOwner, HostedState,
            test_support::{record, seed_session_row_for_provider},
        };
        use crate::services::session_host::registry::session_core_rig_tests::{
            FakeCore, boot_config,
        };
        use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
        use crate::services::tui_prompt_dedupe::{binding_context, binding_events, hosted_listing};
        use std::mem::forget;
        use watch::activity::unbound::live::fixture_tests::Rig;

        let provider = registered.clone().unwrap_or(ProviderKind::Claude);
        let core = FakeCore::start(kind);
        let bound = parent.unwrap_or(id).to_string();
        let unlisted = pending || provider == ProviderKind::Antigravity;
        let config = boot_config(("test-node", &bound, &provider), kind, &[&core]);
        let install = move || {
            let relation = parent.map(|parent| Relation::Child { parent });
            let relation = relation.map(|relation| force_relation_for_test(id, relation));
            (force_config_for_test(&config), relation)
        };
        let install = Arc::new(install);
        let on_worker = install.clone();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(move || {
                binding_events::set_test_root(crate::config::runtime_root().as_deref());
                forget(on_worker());
            })
            .build()
            .unwrap();
        runtime.block_on(async {
            let make = make_shared_data_for_tests_with_storage;
            let mut rig = Rig::new_on(make, id, true, false).await;
            Arc::get_mut(&mut rig.shared)
                .unwrap()
                .set_token_hash_for_test(&format!("desk-{id}"));
            Arc::get_mut(&mut rig.shared).unwrap().provider = provider.clone();
            rig.shared.settings.write().await.provider = provider.clone();
            rig.shared.settings.write().await.owner_user_id = Some(77);
            let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
            if registered.is_some() {
                Arc::get_mut(&mut rig.shared).unwrap().health_registry = Arc::downgrade(&registry);
                rig.shared.settings.write().await.allowed_channel_ids = vec![id];
                registry.register(provider.as_str().into(), rig.shared.clone()).await;
            }
            let agent = &mut rig.config.agents[0];
            agent.provider = provider.as_str().to_owned();
            let mut channel = agent.channels.get("claude").unwrap().clone();
            channel.id = Some(bound.clone());
            agent.channels = crate::config::AgentChannels::new().with(provider.as_str(), channel);
            let path = crate::runtime_layout::config_file_path(rig.root.path());
            std::fs::write(path, serde_yaml::to_string(&rig.config).unwrap()).unwrap();
            crate::config_live_reload::install(rig.config.clone());
            if let Some(parent) = parent {
                use session_runtime::remember_thread_parent_for_tests;
                remember_thread_parent_for_tests(id.into(), parent.into());
            }
            let path = rig.root.path().join("parent.jsonl");
            let first = if provider == ProviderKind::Codex {
                json!({"type":"session_meta","payload":{"id":"parent","source":"cli","originator":"codex-tui","cwd":rig.root.path()}})
            } else { json!({"type":"user","uuid":"a","message":{"content":"turn"}}) };
            std::fs::write(&path,format!("{first}\n")).unwrap();
            let name = provider.build_tmux_session_name(&format!("s1e-{id}"));
            let _turn = if unlisted { None } else { Some(rig.bind_transcript(&provider, &path).await) };
            let nonce = if unlisted {
                let hash = &rig.shared.token_hash;
                let key = adk_session::build_namespaced_session_key(hash, &provider, &name);
                seed_session_row_for_provider(rig.pool(), &key, id, hash, provider.as_str(), None).await;
                crate::services::tmux_common::spawn_markers::write_spawn_nonce(&name).unwrap()
            } else {
                hosted_listing(&name).unwrap().0
            };
            let provider_root = (provider == ProviderKind::Codex)
                .then(|| rig.root.path().canonicalize().unwrap());
            let context = serde_json::from_value(json!({
                "schema":1,"provider":provider.as_str(),"created_at":chrono::Utc::now(),
                "execution_nonce":nonce,"tmux_session":name,"channel_id":id,
                "owner_runtime_root":"fixture","host":"desk","expected_native_session_id":"parent",
                "launch_mode":"fresh","provider_root":provider_root
            }));
            binding_context::PreparedIncarnation::create(context.unwrap()).unwrap();
            let owner = HostedOwner {
                provider: provider.as_str().into(),
                discord_token_hash: rig.shared.token_hash.clone(),
                channel_id: id.to_string(),
                logical_key: name,
                owner_node: "test-node".into(),
                runtime_root: rig.root.path().display().to_string(),
            };
            let mut execution = record(&owner, &nonce, HostedState::Bound);
            execution.expected.as_mut().unwrap().binding_provider=owner.provider.clone();
            if pending { execution.state = HostedState::Pending; }
            let _process = silent.then(|| {
                let child = tokio::process::Command::new("/bin/cat")
                    .stdin(std::process::Stdio::piped())
                    .kill_on_drop(true)
                    .spawn().unwrap();
                core.world().pid = child.id();
                child
            });
            drop(core.take_over_stored(rig.pool(), &mut execution, &[]).await);
            let _hosts = install();
            let keyed = Arc::new(Notify::new());
            let pressed = keyed.clone();
            core.world().on_key = Some(Box::new(move |session, key| {
                match key {
                    "esc" | "escape" => session.report("idle"),
                    _ => session.report("working"),
                }
                pressed.notify_one();
            }));
            let discord = Arc::new(Mutex::new(Reply::default()));
            let (sent, http, server) = desk_discord(id, parent, discord.clone()).await;
            let _rest = crate::services::chat::state::test_rest::install(http.clone());
            let mut desk = Desk {
                serving: tokio::spawn(session_choice::follow(
                    Arc::downgrade(&rig.shared),
                    provider,
                )),
                rig,
                core: &core,
                nonce,
                owner,
                sent,
                discord,
                keyed,
            };
            check(&mut desk).await;
            desk.stop().await;
            server.abort();
            desk.rig.close().await;
        });
    }

    type Sent = tokio::sync::watch::Sender<Vec<(Method, u64, Value)>>;

    async fn desk_discord(
        channel: u64,
        parent: Option<u64>,
        discord: Arc<Mutex<Reply>>,
    ) -> (Sent, Arc<Http>, tokio::task::JoinHandle<()>) {
        let sent = Sent::default();
        let log = sent.clone();
        let app = axum::Router::new().fallback(
            move |method: Method, uri: Uri, bytes: axum::body::Bytes| {
                let log = log.clone();
                let discord = discord.clone();
                async move {
                    if method == Method::GET && uri.path() == format!("/api/v10/channels/{channel}")
                    {
                        let mut reply = discord.lock().unwrap();
                        let archived = reply.archived;
                        if let Some(checked) = &reply.archive_after_read {
                            if archived {
                                checked.notify_one();
                            }
                            reply.archived = true;
                        }
                        return (
                            Code::OK,
                            Json(json!({"id":channel.to_string(),"guild_id":"12",
                            "type":if parent.is_some() {11} else {0},"name":"desk",
                            "thread_metadata": parent.map(|_| json!({"archived":archived,"auto_archive_duration":60})),
                            "parent_id":parent.map(|p| p.to_string())})),
                        );
                    }
                    if method == Method::PATCH {
                        let mut reply = discord.lock().unwrap();
                        reply.patches.send_modify(|count| *count += 1);
                        if let Some(code) = reply.patch.take() {
                            let error = match code {
                                Code::NOT_FOUND => 10003,
                                Code::BAD_REQUEST => 50083,
                                _ => 50013,
                            };
                            return (code, Json(json!({"message":"edit failed","code":error})));
                        }
                    }
                    let hold = discord
                        .lock()
                        .unwrap()
                        .hold
                        .take_if(|_| method == Method::POST);
                    let mut body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
                    let mut upload = None;
                    if bytes.starts_with(b"--") {
                        if discord.lock().unwrap().refuse_upload {
                            return (
                                Code::BAD_REQUEST,
                                Json(json!({"message":"upload failed","code":40005})),
                            );
                        }
                        let wire = std::str::from_utf8(&bytes).unwrap();
                        let boundary = wire.lines().next().unwrap();
                        for part in wire.split(boundary) {
                            let Some((header, value)) = part.split_once("\r\n\r\n") else {
                                continue;
                            };
                            let value = value.strip_suffix("\r\n").unwrap();
                            if header.contains("name=\"payload_json\"") {
                                body = serde_json::from_str(value).unwrap();
                            } else if header.contains("filename=\"command.txt\"") {
                                upload = Some(value.to_owned());
                            }
                        }
                    }
                    let mut reply = message();
                    log.send_modify(|log| {
                        let posts = log.iter().filter(|(how, ..)| *how == Method::POST).count();
                        let last = uri.path().rsplit('/').next().unwrap_or_default();
                        let id = last.parse().unwrap_or(posts as u64 + 1);
                        reply["id"] = json!(id.to_string());
                        reply["channel_id"] = json!(channel.to_string());
                        let mut state = discord.lock().unwrap();
                        if let Some(mut content) = upload {
                            if state.cut_upload {
                                content.pop();
                            }
                            state.upload = Some((id, content, Value::Null));
                        }
                        if let Some((at, content, parts)) = &mut state.upload && *at == id {
                            if method != Method::GET {
                                *parts = attachment(&body, content.len());
                            }
                            reply["flags"] = json!(32772);
                            reply["components"] = parts.clone();
                        } else if method == Method::GET {
                            if let Some((_, _, saved)) = log.iter().rev().find(|(_, at, _)| *at == id) {
                                reply["components"] = saved["components"].clone();
                            }
                        } else {
                            reply["components"] = body["components"].clone();
                        }
                        if state.cut_body && let Some(parts) = reply["components"][0]["components"].as_array_mut() {
                            for part in parts {
                                if let Some((prefix, _)) = part["content"].as_str().and_then(|s| s.split_once("printf ")) {
                                    part["content"] = json!(prefix);
                                }
                            }
                        }
                        if method != Method::GET {
                            log.push((method, id, body));
                        }
                    });
                    if let Some((entered, release)) = hold {
                        entered.notify_one();
                        await_within(release.notified(), WAIT_CAP).await;
                    }
                    (Code::OK, Json(reply))
                }
            },
        );
        let app = app.route(
            &format!("/api/v10/channels/{channel}/typing"),
            axum::routing::post(|| async { Code::NO_CONTENT }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = poise::serenity_prelude::HttpBuilder::new("desk")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (sent, Arc::new(http), server)
    }

    pub fn buttons(card: &Value) -> Vec<(String, String, bool)> {
        match card {
            Value::Array(items) => items.iter().flat_map(buttons).collect(),
            Value::Object(fields) if fields.get("type") == Some(&json!(2)) => {
                let text = |name: &str| card[name].as_str().unwrap_or_default().to_owned();
                vec![(text("label"), text("custom_id"), card["disabled"] == true)]
            }
            Value::Object(fields) => fields.values().flat_map(buttons).collect(),
            _ => Vec::new(),
        }
    }

    pub fn controls(card: &Value) -> Vec<(u64, String, bool)> {
        match card {
            Value::Array(items) => items.iter().flat_map(controls).collect(),
            Value::Object(fields) => match (card["type"].as_u64(), card["custom_id"].as_str()) {
                (Some(kind), Some(id)) => vec![(kind, id.into(), card["disabled"] == true)],
                _ => fields.values().flat_map(controls).collect(),
            },
            _ => Vec::new(),
        }
    }

    impl Desk<'_> {
        pub async fn hook(&self, kind: &str, tool: &str, id: Option<&str>, more: Value) {
            self.request("claude", kind, tool, id, more, false)
                .await
                .unwrap();
        }

        pub async fn codex_hook(&self, kind: &str, more: Value) {
            self.request("codex", kind, "", None, more, false)
                .await
                .unwrap();
        }

        pub fn permission(&self, tool: &str, more: Value) -> tokio::task::JoinHandle<Value> {
            self.request("claude", "PermissionRequest", tool, None, more, true)
        }

        pub fn claude_permission(&mut self, command: &str) -> tokio::task::JoinHandle<Value> {
            use crate::services::tui_prompt_dedupe::binding_context::{
                PreparedIncarnation, execution_context,
            };
            let mut context = execution_context(self.owner.provider.as_str(), &self.nonce).unwrap();
            context.provider = "claude".into();
            context.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
            let nonce = std::mem::replace(&mut self.nonce, context.execution_nonce.clone());
            PreparedIncarnation::create(context).unwrap();
            let asked = self.permission("Bash", json!({"tool_input":{"command":command}}));
            self.nonce = nonce;
            asked
        }

        fn request(
            &self,
            provider: &str,
            kind: &str,
            tool: &str,
            id: Option<&str>,
            more: Value,
            live: bool,
        ) -> tokio::task::JoinHandle<Value> {
            use crate::services::claude_tui::hook_server::{
                HookServerState, hook_receiver_router_with_state, relay_receipts,
            };
            use crate::services::tui_prompt_dedupe::binding_context::{
                BINDING_HEADER, CapturedContext, HookBindingEnvelope, execution_context,
            };
            use tower::ServiceExt;
            let mut payload = json!({"prompt_id":"turn","tool_name":tool,"tool_use_id":id});
            let fields = payload.as_object_mut().unwrap();
            fields.extend(more.as_object().unwrap().clone());
            let context = execution_context(provider, &self.nonce).unwrap();
            let envelope = HookBindingEnvelope {
                context: CapturedContext::Captured(context.into()),
                observed: Default::default(),
            };
            let now = chrono::Utc::now();
            let request =
                axum::http::Request::post(format!("/hooks/{provider}/{kind}?session_id=parent"))
                    .header("content-type", "application/json")
                    .header(BINDING_HEADER, envelope.encode().unwrap())
                    .header(
                        relay_receipts::RELAY_REQUEST_ID_HEADER,
                        uuid::Uuid::new_v4().to_string(),
                    )
                    .header(relay_receipts::RELAY_PUBLISHED_AT_HEADER, now.to_rfc3339())
                    .header(
                        relay_receipts::RELAY_DEADLINE_HEADER,
                        (now + chrono::Duration::minutes(1)).to_rfc3339(),
                    )
                    .body(axum::body::Body::from(payload.to_string()))
                    .unwrap();
            let mut request = request;
            if live {
                request
                    .headers_mut()
                    .insert("x-agentdesk-permission", "live".parse().unwrap());
            }
            let router = hook_receiver_router_with_state(HookServerState::new());
            tokio::spawn(async move {
                let response = router.oneshot(request).await.unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(status, Code::ACCEPTED, "{}", body["reason"]);
                body
            })
        }

        pub async fn folder(&self) {
            self.core.world().sessions[0].cwd = json!("/tmp/workspace");
            self.ask("permission", "trust this folder").await;
        }

        pub async fn bash(&self, id: &str, command: &str) {
            let input = json!({"tool_input":{"command":command}});
            self.hook("PreToolUse", "Bash", Some(id), input).await;
            let asked = json!({"tool_input":{"command":command},"permission_suggestions":[
                {"type":"addRules","behavior":"allow","destination":"localSettings"}]});
            self.hook("PermissionRequest", "Bash", None, asked).await;
        }

        pub async fn tick(&self) {
            let shared = &self.rig.shared;
            if shared.provider == ProviderKind::Antigravity {
                let bot = &shared.token_hash;
                let agy = &shared.provider;
                let run = watch::activity::choice_window::channel_execution(
                    self.rig.pool(),
                    bot,
                    agy,
                    self.rig.channel,
                )
                .await
                .unwrap();
                crate::services::chat::agy_delivery::observe_screen_for_tests(&run).await;
                return;
            }
            let _ = watch::activity::Reading::supervised_for_tests(shared, self.rig.channel)
                .await
                .publish_if_current(|| ())
                .await;
        }

        pub async fn ask(&self, kind: &'static str, msg: &str) {
            self.core.world().sessions[0].ask(kind, msg);
            self.tick().await;
        }

        pub async fn card(&self, method: Method, id: u64, says: &str) -> Value {
            let mut seen = self.sent.subscribe();
            let found = |(how, at, body): &&(Method, u64, Value)| {
                *how == method && *at == id && body.to_string().contains(says)
            };
            let log = seen.wait_for(|log| log.iter().any(|sent| found(&sent)));
            let log = await_within(log, WAIT_CAP).await.unwrap();
            log.iter().find(found).unwrap().2.clone()
        }

        pub async fn answerable(&self, id: u64) {
            let stored = async {
                loop {
                    let row = sqlx::query_scalar::<_, String>(
                        "SELECT value FROM kv_meta WHERE key LIKE 'session_choice:%'",
                    );
                    let row = row.fetch_optional(self.rig.pool()).await.unwrap();
                    let card: Value =
                        serde_json::from_str(&row.unwrap_or_default()).unwrap_or_default();
                    if card["message"] == id
                        && card["state"] == "open"
                        && card["shown"] == card["revision"]
                    {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            };
            await_within(stored, WAIT_CAP).await;
        }

        pub async fn shown(&self, id: u64) -> Value {
            self.answerable(id).await;
            self.sent
                .borrow()
                .iter()
                .rev()
                .find(|(_, at, _)| *at == id)
                .unwrap()
                .2
                .clone()
        }

        pub async fn disabled(&self, id: u64) -> Value {
            let mut seen = self.sent.subscribe();
            let closed = |(how, at, body): &&(Method, u64, Value)| {
                *how == Method::PATCH
                    && *at == id
                    && !body.to_string().contains("답을 전달하는 중이에요.")
                    && controls(body).iter().all(|control| control.2)
            };
            let log = seen.wait_for(|log| log.iter().any(|sent| closed(&sent)));
            let log = await_within(log, WAIT_CAP).await.unwrap();
            log.iter().find(closed).unwrap().2.clone()
        }

        pub async fn closed_with(&self, id: u64, result: &str) {
            let card = self.disabled(id).await;
            assert!(card.to_string().contains(result), "{card}");
        }

        pub async fn press(&self, id: u64, card: &Value, index: usize) -> bool {
            self.press_as((77, false), id, card, index).await
        }

        pub async fn press_as(
            &self,
            who: (u64, bool),
            id: u64,
            card: &Value,
            index: usize,
        ) -> bool {
            assert!(!buttons(card)[index].2);
            let data = json!({"custom_id":buttons(card)[index].1,"component_type":2});
            self.interact(who, id, data).await
        }

        pub async fn choose(&self, id: u64, card: &Value, values: &[&str]) -> bool {
            let menu = controls(card).into_iter().find(|control| control.0 == 3);
            let (_, custom_id, disabled) = menu.unwrap();
            assert!(!disabled);
            let data = json!({"custom_id":custom_id,"component_type":3,"values":values});
            self.interact((77, false), id, data).await
        }

        pub async fn write(
            &self,
            (user, bot): (u64, bool),
            id: u64,
            card: &Value,
            text: &str,
        ) -> &'static str {
            let (_, custom_id, disabled) = buttons(card).pop().unwrap();
            assert!(!disabled);
            let channel = self.rig.channel.to_string();
            let mut shown = message();
            shown["id"] = json!(id.to_string());
            shown["channel_id"] = json!(channel);
            shown["author"]["bot"] = json!(true);
            let form = serde_json::from_value(json!({
                "id":"9001","application_id":"99","type":5,"guild_id":"12",
                "data":{"custom_id":custom_id,"components":[{"type":1,"components":[
                    {"type":4,"custom_id":"answer","value":text}]}]},
                "channel_id":channel,"user":{"id":user.to_string(),"username":"anyone","discriminator":null,"bot":bot},
                "token":"t","version":1,"locale":"ko","entitlements":[],
                "authorizing_integration_owners":{},"attachment_size_limit":1,"message":shown
            }))
            .unwrap();
            let shared = &self.rig.shared;
            let access = shared.choice_access(self.rig.channel);
            session_choice::receipt(
                session_choice::write(self.rig.pool(), access, &form, &shared.provider).await,
            )
        }

        async fn interact(&self, (user, bot): (u64, bool), id: u64, data: Value) -> bool {
            let mut shown = message();
            shown["id"] = json!(id.to_string());
            let channel = self.rig.channel.to_string();
            shown["channel_id"] = json!(channel);
            shown["author"]["bot"] = json!(true);
            if let Some((at, _, parts)) = &self.discord.lock().unwrap().upload
                && *at == id
            {
                shown["flags"] = json!(32772);
                shown["components"] = parts.clone();
            }
            let click: ComponentInteraction = serde_json::from_value(json!({
                "id":"9001","application_id":"99","type":3,"guild_id":"12",
                "data":data,
                "channel_id":channel,"user":{"id":user.to_string(),"username":"anyone","discriminator":null,"bot":bot},
                "token":"t","version":1,"locale":"ko","entitlements":[],
                "authorizing_integration_owners":{},"attachment_size_limit":1,"message":shown
            }))
            .unwrap();
            session_choice::click(
                self.rig.pool(),
                self.rig
                    .shared
                    .choice_access(crate::services::chat::ids::channel_id(click.channel_id)),
                &click,
                &self.rig.shared.provider,
            )
            .await
            .unwrap_or_else(|error| {
                assert_eq!(
                    session_choice::receipt(Err(error)),
                    "이 봇을 사용할 권한이 없어요."
                );
                None
            })
            .is_some()
        }

        pub fn keys(&self) -> Vec<String> {
            self.core.world().sessions[0].keys.clone()
        }

        pub fn posts(&self) -> usize {
            let sent = self.sent.borrow();
            sent.iter().filter(|(how, ..)| *how == Method::POST).count()
        }

        pub fn order(&self, id: u64, says: &str, then: u64) -> bool {
            let sent = self.sent.borrow();
            let closed = sent.iter().position(|(how, at, body)| {
                *how == Method::PATCH && *at == id && body.to_string().contains(says)
            });
            let next = sent
                .iter()
                .position(|(how, at, _)| *how == Method::POST && *at == then);
            closed.is_some() && closed < next
        }

        pub async fn renewed(&self, id: u64, old: &Value) -> Value {
            let edited = async {
                while controls(&self.shown(id).await) == controls(old) {
                    tokio::task::yield_now().await;
                }
            };
            await_within(edited, WAIT_CAP).await;
            self.shown(id).await
        }

        pub async fn restart(&mut self, meanwhile: impl FnOnce(&mut CoreSession)) {
            self.relaunch(meanwhile).await;
            self.tick().await;
        }

        pub(in crate::services::chat::button_cards) async fn relaunch(
            &mut self,
            meanwhile: impl FnOnce(&mut CoreSession),
        ) {
            use watch::activity::choice_window::CHOICE_WINDOWS;
            self.stop().await;
            if self.rig.shared.provider == ProviderKind::Claude {
                self.hook("Stop", "", None, json!({})).await;
            }
            CHOICE_WINDOWS
                .send_modify(|windows| drop(windows.active.remove(&self.rig.channel.get())));
            meanwhile(&mut self.core.world().sessions[0]);
            self.serving = tokio::spawn(session_choice::follow(
                Arc::downgrade(&self.rig.shared),
                self.rig.shared.provider.clone(),
            ));
        }

        pub(in crate::services::chat::button_cards) async fn stop(&mut self) {
            if !self.serving.is_finished() {
                self.serving.abort();
                let _ = await_within(&mut self.serving, WAIT_CAP).await;
            }
        }
    }
}
