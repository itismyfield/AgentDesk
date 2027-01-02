use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::test_support::wait::{WAIT_CAP, await_within};

const GUILD: u64 = 500;
const CATEGORY: u64 = 600;
const OTHER_CATEGORY: u64 = 601;
const ADMIN_ROLE: u64 = 700;

type FakeChannel = (u64, serenity::ChannelType, u64, String);

#[derive(Clone, Default)]
struct Discord {
    channels: Arc<Mutex<Vec<FakeChannel>>>,
    lists: Arc<AtomicUsize>,
    posts: Arc<AtomicUsize>,
    admin: Arc<AtomicBool>,
    lose_create: Arc<AtomicBool>,
    channel_status: Arc<Mutex<Option<StatusCode>>>,
    hold_first_list: Option<(Arc<Notify>, Arc<Notify>)>,
}

impl Discord {
    fn add(&self, id: u64, kind: serenity::ChannelType, parent: u64, name: &str) {
        self.channels
            .lock()
            .unwrap()
            .push((id, kind, parent, name.into()));
    }
}

fn channel_json(&(id, kind, parent, ref name): &FakeChannel) -> Value {
    let mut channel = serenity::GuildChannel::default();
    channel.id = serenity::ChannelId::new(id);
    channel.guild_id = serenity::GuildId::new(GUILD);
    channel.name = name.clone();
    channel.kind = kind;
    if name == "restricted" {
        channel
            .permission_overwrites
            .push(serenity::PermissionOverwrite {
                kind: serenity::PermissionOverwriteType::Member(serenity::UserId::new(2)),
                deny: serenity::Permissions::VIEW_CHANNEL,
                allow: serenity::Permissions::empty(),
            });
    }
    channel.parent_id = std::num::NonZeroU64::new(parent).map(serenity::ChannelId::from);
    serde_json::to_value(channel).unwrap()
}

fn failure(status: StatusCode) -> Response {
    (status, Json(json!({"message": "fake failure", "code": 0}))).into_response()
}

async fn list(State(d): State<Discord>) -> Json<Value> {
    let snapshot: Vec<Value> = d
        .channels
        .lock()
        .unwrap()
        .iter()
        .map(channel_json)
        .collect();
    if d.lists.fetch_add(1, SeqCst) == 0
        && let Some((entered, release)) = &d.hold_first_list
    {
        entered.notify_one();
        release.notified().await;
    }
    Json(Value::Array(snapshot))
}

async fn create(State(d): State<Discord>, Json(body): Json<Value>) -> Response {
    let number = d.posts.fetch_add(1, SeqCst) as u64;
    let parent = body["parent_id"]
        .as_str()
        .map(|v| v.parse().unwrap())
        .unwrap_or_default();
    if parent == 0 {
        assert_eq!(body["position"], 0);
        assert_eq!(body["permission_overwrites"][0]["id"], GUILD.to_string());
        assert_eq!(
            body["permission_overwrites"][0]["deny"],
            serenity::Permissions::VIEW_CHANNEL.bits().to_string()
        );
    }
    let kind = serenity::ChannelType::from(body["type"].as_u64().unwrap_or(0) as u8);
    let created = (
        900 + number,
        kind,
        parent,
        body["name"].as_str().unwrap().into(),
    );
    if d.lose_create.load(SeqCst) {
        return failure(StatusCode::BAD_GATEWAY);
    }
    d.channels.lock().unwrap().push(created.clone());
    Json(channel_json(&created)).into_response()
}

async fn channel(State(d): State<Discord>, Path(id): Path<u64>) -> Response {
    if let Some(status) = *d.channel_status.lock().unwrap() {
        return failure(status);
    }
    match d.channels.lock().unwrap().iter().find(|c| c.0 == id) {
        Some(found) => Json(channel_json(found)).into_response(),
        None => failure(StatusCode::NOT_FOUND),
    }
}

async fn fake_discord(d: Discord) -> serenity::Http {
    let mut me = serenity::User::default();
    me.id = serenity::UserId::new(1);
    let mut owner = serenity::Member::default();
    owner.user.id = me.id;
    let mut reader = serenity::Member::default();
    reader.user.id = serenity::UserId::new(2);
    let mut guild = serenity::Guild::default();
    guild.id = serenity::GuildId::new(GUILD);
    guild.owner_id = me.id;
    let mut everyone = serenity::Role::default();
    everyone.id = serenity::RoleId::new(GUILD);
    everyone.permissions = serenity::Permissions::VIEW_CHANNEL
        | serenity::Permissions::READ_MESSAGE_HISTORY
        | serenity::Permissions::SEND_MESSAGES_IN_THREADS;
    guild.roles.insert(everyone.id, everyone);
    let mut admin_role = serenity::Role::default();
    admin_role.id = serenity::RoleId::new(ADMIN_ROLE);
    admin_role.permissions = serenity::Permissions::ADMINISTRATOR;
    guild.roles.insert(admin_role.id, admin_role);
    let guild = serenity::PartialGuild::from(guild);
    let members = json!([owner, reader]);
    let mut member = serde_json::to_value(owner).unwrap();
    member["roles"] = json!([ADMIN_ROLE.to_string()]);
    let admin = d.admin.clone();
    let roles = move || {
        let mut role = serenity::Role::default();
        role.id = serenity::RoleId::new(ADMIN_ROLE);
        if admin.load(SeqCst) {
            role.permissions = serenity::Permissions::ADMINISTRATOR;
        }
        Json(json!([role]))
    };
    let app = Router::new()
        .route(
            "/api/v10/guilds/{g}",
            get(move || async move { Json(guild) }),
        )
        .route(
            "/api/v10/guilds/{g}/members",
            get(move || async move { Json(members) }),
        )
        .route("/api/v10/guilds/{g}/channels", get(list).post(create))
        .route("/api/v10/channels/{id}", get(channel))
        .route("/api/v10/users/@me", get(move || async move { Json(me) }))
        .route(
            "/api/v10/guilds/{g}/members/{u}",
            get(move || async move { Json(member) }),
        )
        .route(
            "/api/v10/guilds/{g}/roles",
            get(move || async move { roles() }),
        )
        .with_state(d);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    serenity::HttpBuilder::new("test-token")
        .proxy(proxy)
        .ratelimiter_disabled(true)
        .build()
}

async fn resolve(
    pool: &PgPool,
    http: &serenity::Http,
    config: &DecisionsConfig,
) -> Result<ResolvedForum, ForumError> {
    let (guild, category) = (
        serenity::GuildId::new(GUILD),
        serenity::ChannelId::new(CATEGORY),
    );
    resolve_or_create(pool, http, config, guild, Some(category), "decision", None).await
}

async fn pg_with(d: &Discord) -> (TestPostgresDb, PgPool, Arc<serenity::Http>) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    (db, pool, Arc::new(fake_discord(d.clone()).await))
}

#[test]
fn channel_create_forum_kind_accepts_a_root_or_quiet_parent() {
    use crate::cli::args::{Commands, DiscordAction};
    use crate::cli::discord_channel_create::ChannelKind;
    #[derive(clap::Parser)]
    struct Probe {
        #[command(subcommand)]
        command: Commands,
    }
    let parse = |extra: &[&str]| {
        let base = [
            "agentdesk",
            "discord",
            "channel-create",
            "--name",
            "decision",
        ];
        let parsed = <Probe as clap::Parser>::try_parse_from(base.iter().chain(extra));
        parsed.map(|probe| match probe.command {
            Commands::Discord {
                action: DiscordAction::ChannelCreate { kind, .. },
            } => kind,
            _ => panic!("not channel-create"),
        })
    };
    assert_eq!(parse(&[]).unwrap(), ChannelKind::Text);
    assert_eq!(parse(&["--kind", "forum"]).unwrap(), ChannelKind::Forum);
    let forum = parse(&["--kind", "forum", "--category-id", "6"]);
    assert_eq!(forum.unwrap(), ChannelKind::Forum);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decision_forum_pg_concurrent_callers_create_one_forum() {
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let d = Discord {
        hold_first_list: Some((entered.clone(), release.clone())),
        ..Default::default()
    };
    d.admin.store(true, SeqCst);
    let (db, pool, http) = pg_with(&d).await;
    let config = DecisionsConfig {
        quiet_categories: vec![CATEGORY.to_string()],
        ..Default::default()
    };
    let call = || {
        let (pool, http, config) = (pool.clone(), http.clone(), config.clone());
        tokio::spawn(async move { resolve(&pool, &http, &config).await })
    };
    let first = call();
    await_within(entered.notified(), WAIT_CAP).await;
    let second = call();
    await_within(
        async {
            let waiting =
                "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
            while d.lists.load(SeqCst) < 2
                && sqlx::query_scalar::<_, i64>(waiting)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    == 0
            {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        },
        WAIT_CAP,
    )
    .await;
    release.notify_one();
    let first = await_within(first, WAIT_CAP).await.unwrap().unwrap();
    let second = await_within(second, WAIT_CAP).await.unwrap().unwrap();
    assert_eq!(
        d.posts.load(SeqCst),
        1,
        "one create for two concurrent callers"
    );
    assert_eq!(first.id, second.id);
    assert_eq!([first.created, second.created], [true, false]);
    let kinds: Vec<_> = d.channels.lock().unwrap().iter().map(|c| c.1).collect();
    assert_eq!(
        kinds,
        [serenity::ChannelType::Forum],
        "the create body asked for a forum"
    );
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_forum_pg_unknown_create_is_never_resent() {
    let d = Discord::default();
    d.admin.store(true, SeqCst);
    d.lose_create.store(true, SeqCst);
    let (db, pool, http) = pg_with(&d).await;
    let config = DecisionsConfig {
        quiet_categories: vec![CATEGORY.to_string()],
        ..Default::default()
    };
    for _ in 0..2 {
        let error = resolve(&pool, &http, &config).await.unwrap_err();
        assert!(matches!(error, ForumError::CreateUnknown), "{error}");
    }
    assert_eq!(
        d.posts.load(SeqCst),
        1,
        "a create with an unknown result is not sent again"
    );
    d.add(950, serenity::ChannelType::Forum, CATEGORY, "decision");
    let adopted = resolve_or_create(
        &pool,
        &http,
        &config,
        serenity::GuildId::new(GUILD),
        Some(serenity::ChannelId::new(CATEGORY)),
        "게임-결정",
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        (adopted.id, adopted.created, d.posts.load(SeqCst)),
        (950, false, 1)
    );
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_forum_pg_reuses_existing_and_rechecks_the_cache() {
    let d = Discord::default();
    d.add(10, serenity::ChannelType::Text, CATEGORY, "decision");
    d.add(11, serenity::ChannelType::Forum, OTHER_CATEGORY, "decision");
    let (db, pool, http) = pg_with(&d).await;
    let config = DecisionsConfig {
        quiet_categories: vec![CATEGORY.to_string()],
        ..Default::default()
    };
    let error = resolve(&pool, &http, &config).await.unwrap_err();
    assert!(matches!(error, ForumError::InventoryUnavailable), "{error}");

    d.add(12, serenity::ChannelType::Forum, CATEGORY, "decision");
    let found = resolve(&pool, &http, &config).await.unwrap();
    assert_eq!((found.id, found.created), (12, false));
    let lists = d.lists.load(SeqCst);
    assert_eq!(resolve(&pool, &http, &config).await.unwrap(), found);
    assert_eq!(
        d.lists.load(SeqCst),
        lists,
        "a valid cached forum needs no channel list"
    );

    *d.channel_status.lock().unwrap() = Some(StatusCode::FORBIDDEN);
    let error = resolve(&pool, &http, &config).await.unwrap_err();
    assert!(matches!(error, ForumError::Discord(_)), "{error}");
    *d.channel_status.lock().unwrap() = None;

    d.channels
        .lock()
        .unwrap()
        .iter_mut()
        .find(|c| c.0 == 12)
        .unwrap()
        .2 = OTHER_CATEGORY;
    d.admin.store(true, SeqCst);
    let error = resolve(&pool, &http, &config).await.unwrap_err();
    assert!(matches!(error, ForumError::OverrideInvalid(_)));
    d.add(13, serenity::ChannelType::Forum, CATEGORY, "decision");
    d.add(14, serenity::ChannelType::Forum, CATEGORY, "decision");
    assert_eq!(d.posts.load(SeqCst), 0);
    let mut config = DecisionsConfig {
        quiet_categories: vec![CATEGORY.to_string()],
        ..Default::default()
    };
    config
        .quiet_forums_by_category
        .insert(CATEGORY.to_string(), "13".into());
    assert_eq!(resolve(&pool, &http, &config).await.unwrap().id, 13);
    config
        .quiet_forums_by_category
        .insert(CATEGORY.to_string(), "10".into());
    let error = resolve(&pool, &http, &config).await.unwrap_err();
    assert!(matches!(error, ForumError::OverrideInvalid(_)), "{error}");
    db.drop().await;
}

#[test]
fn tag_names_are_normalized_distinct_and_bounded_by_utf16() {
    let mut config = crate::config::Config::default();
    for (id, name) in [
        ("a", " Ｌａｂ "),
        ("b", "Lab"),
        ("c", "🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀"),
        ("d", "  "),
    ] {
        config.workspaces.insert(
            id.into(),
            crate::config::WorkspaceConfig {
                name: name.into(),
                ..Default::default()
            },
        );
    }
    let a = tags::tag_name(&config, "a").unwrap();
    let b = tags::tag_name(&config, "b").unwrap();
    let c = tags::tag_name(&config, "c").unwrap();
    assert_ne!(a, b);
    assert!(a.starts_with("Lab-") && b.starts_with("Lab-"));
    assert!(c.encode_utf16().count() <= 20);
    assert!(tags::tag_name(&config, "d").is_none());
    assert_eq!(tags::tag_name(&config, "a"), Some(a));
}

#[test]
fn tag_channel_mapping_uses_explicit_thread_then_parent_never_unknown() {
    let mut config = crate::config::Config::default();
    for id in ["a", "b"] {
        config.workspaces.insert(
            id.into(),
            crate::config::WorkspaceConfig {
                name: id.into(),
                ..Default::default()
            },
        );
    }
    let mapping = &mut config.discord.decisions.workspace_by_channel;
    mapping.insert("101".into(), "a".into());
    mapping.insert("102".into(), "b".into());
    mapping.insert("103".into(), "missing".into());
    assert_eq!(
        tags::channel_workspace(&config, "102", Some("101"), ""),
        Some("b")
    );
    assert_eq!(
        tags::channel_workspace(&config, "104", Some("101"), ""),
        Some("a")
    );
    assert_eq!(
        tags::channel_workspace(&config, "103", Some("101"), ""),
        None
    );
    assert_eq!(tags::channel_workspace(&config, "105", None, ""), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forum_tag_patch_preserves_existing_fields_and_serializes_concurrent_callers() {
    use axum::routing::get;
    let original =
        json!({"id": "1", "name": "keep", "moderated": true, "emoji_id": "99", "emoji_name": null});
    let value = Arc::new(Mutex::new(
        json!({"type":15,"flags":0,"available_tags":[original.clone()]}),
    ));
    let patches = Arc::new(AtomicUsize::new(0));
    let get_value = value.clone();
    let patch_value = value.clone();
    let patch_counter = patches.clone();
    let router = Router::new().route(
        "/api/v10/channels/{id}",
        get(move || {
            let value = get_value.lock().unwrap().clone();
            async move { Json(value) }
        })
        .patch(move |Json(mut body): Json<Value>| {
            let mut value = patch_value.lock().unwrap();
            patch_counter.fetch_add(1, SeqCst);
            body["available_tags"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap()["id"] = json!("2");
            value["available_tags"] = body["available_tags"].clone();
            let response = value.clone();
            async move { Json(response) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let http = serenity::HttpBuilder::new("test-token")
        .proxy(proxy)
        .ratelimiter_disabled(true)
        .build();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut config = crate::config::Config::default();
    config.workspaces.insert(
        "a".into(),
        crate::config::WorkspaceConfig {
            name: "new".into(),
            ..Default::default()
        },
    );
    let forum = serenity::ChannelId::new(20);
    let (left, right) = tokio::join!(
        tags::prepare(&pool, &http, forum, &config, Some("a")),
        tags::prepare(&pool, &http, forum, &config, Some("a")),
    );
    assert_eq!(left.unwrap(), Some(2));
    assert_eq!(right.unwrap(), Some(2));
    assert_eq!(patches.load(SeqCst), 1);
    assert_eq!(value.lock().unwrap()["available_tags"][0], original);
    value.lock().unwrap()["flags"] = json!(serenity::ChannelFlags::REQUIRE_TAG.bits());
    assert!(matches!(
        tags::prepare(&pool, &http, forum, &config, None).await,
        Err(ForumError::RequiresTag)
    ));
    assert_eq!(patches.load(SeqCst), 1);
    db.drop().await;
}

#[tokio::test]
async fn separate_sources_share_one_approved_root_and_audience_changes_stop_new_posts_pg() {
    use crate::config::decisions::RootForum;
    let d = Discord::default();
    d.admin.store(true, SeqCst);
    let guild = serenity::GuildId::new(GUILD);
    for (category, source) in [(600, 31), (601, 32), (602, 33)] {
        d.add(category, serenity::ChannelType::Category, 0, "category");
        d.add(
            source,
            serenity::ChannelType::Text,
            category,
            if source == 31 { "restricted" } else { "source" },
        );
    }
    d.add(100, serenity::ChannelType::Forum, 600, "decision");
    let (db, pool, http) = pg_with(&d).await;
    let mut config = DecisionsConfig::default();
    let first = resolve_or_create(&pool, &http, &config, guild, None, "decision", None)
        .await
        .unwrap();
    assert_eq!(d.posts.load(SeqCst), 1);
    assert!(first.created);
    assert_ne!(first.id, 100);
    let root = serenity::ChannelId::new(first.id);
    let before = audience::inspect(&http, guild, root, &config, None)
        .await
        .unwrap();
    assert_eq!(
        before
            .sources
            .iter()
            .find(|s| s.channel == 31)
            .unwrap()
            .gained_viewers,
        1
    );
    config.root_forums_by_guild.insert(
        guild.to_string(),
        RootForum {
            forum_id: root.to_string(),
            audience_digest: "unapproved".into(),
        },
    );
    let id = serenity::ChannelId::new;
    let first_source = Some(id(600));
    assert!(
        resolve_publication(&pool, &http, &config, guild, first_source, id(31), true)
            .await
            .is_err()
    );
    config
        .root_forums_by_guild
        .get_mut(&guild.to_string())
        .unwrap()
        .audience_digest = before.audience_digest;
    for (category, source) in [(600, 31), (601, 32), (602, 33)] {
        assert_eq!(
            resolve_publication(
                &pool,
                &http,
                &config,
                guild,
                Some(id(category)),
                id(source),
                true
            )
            .await
            .unwrap()
            .id,
            root.get()
        );
    }
    assert!(
        resolve_publication(&pool, &http, &config, guild, first_source, id(31), false)
            .await
            .is_err()
    );
    d.add(35, serenity::ChannelType::Text, 602, "new-source");
    assert_eq!(
        resolve_publication(&pool, &http, &config, guild, Some(id(602)), id(35), true)
            .await
            .unwrap()
            .id,
        root.get()
    );
    assert_eq!(d.posts.load(SeqCst), 1);
    db.drop().await;
}

#[test]
fn tag_workspace_fallback_matches_explicit_unique_root_on_the_current_node() {
    let mut config = crate::config::Config::default();
    config.agents.push(serde_yaml::from_str(
        "id: a\nname: A\nchannels:\n  codex: {id: '101', workspace: /workspace/lab/sub}\n  claude: {id: '102', workspace: /workspace/laboratory}\n  agy: {id: '103', workspace: /workspace/lab/../other}\n",
    ).unwrap());
    config.workspaces.insert(
        "lab".into(),
        crate::config::WorkspaceConfig {
            name: "Lab".into(),
            worktree_dirs: [("node".into(), "/workspace/lab".into())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    );
    assert_eq!(
        tags::channel_workspace(&config, "101", None, "node"),
        Some("lab")
    );
    assert_eq!(tags::channel_workspace(&config, "102", None, "node"), None);
    assert_eq!(tags::channel_workspace(&config, "103", None, "node"), None);
    assert_eq!(tags::channel_workspace(&config, "101", None, "other"), None);
    config.workspaces.insert(
        "ambiguous".into(),
        crate::config::WorkspaceConfig {
            name: "Ambiguous".into(),
            worktree_dirs: [("node".into(), "/workspace".into())].into_iter().collect(),
            ..Default::default()
        },
    );
    assert_eq!(tags::channel_workspace(&config, "101", None, "node"), None);
}
