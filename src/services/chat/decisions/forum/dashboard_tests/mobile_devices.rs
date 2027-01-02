use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use sha2::{Digest, Sha256};

use super::*;
use crate::config::MobileConfig;

mod cards;

const ORIGIN: &str = "https://mobile.example.test";
const OPEN: &str = "/api/mobile/v2/pairings";
const DEVICE: &str = "/api/mobile/v2/device";
const RELAY: &str = "/mobile/v2/bridge";

fn b64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

struct Key {
    pair: EcdsaKeyPair,
    jwk: Value,
    thumbprint: String,
}

impl Key {
    fn new() -> Self {
        let (kind, random) = (&ECDSA_P256_SHA256_FIXED_SIGNING, SystemRandom::new());
        let stored = EcdsaKeyPair::generate_pkcs8(kind, &random).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(kind, stored.as_ref(), &random).unwrap();
        let point: &[u8] = pair.public_key().as_ref();
        let (x, y) = (b64(&point[1..33]), b64(&point[33..]));
        let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
        Self {
            jwk: json!({"kty": "EC", "crv": "P-256", "x": x, "y": y}),
            thumbprint: b64(Sha256::digest(canonical)),
            pair,
        }
    }

    fn sign(&self, kind: &str, claims: Value) -> String {
        let header = json!({"typ": kind, "alg": "ES256", "jwk": self.jwk});
        let message = format!("{}.{}", b64(header.to_string()), b64(claims.to_string()));
        let signature = self.pair.sign(&SystemRandom::new(), message.as_bytes());
        format!("{message}.{}", b64(signature.unwrap()))
    }

    fn proof(&self, method: &str, path: &str, body: &str) -> String {
        self.sign(
            "dpop+jwt",
            json!({
                "htm": method, "htu": format!("{ORIGIN}{path}"),
                "iat": chrono::Utc::now().timestamp(), "jti": Uuid::new_v4(),
                "body_sha256": b64(Sha256::digest(body)),
            }),
        )
    }
}

struct Phone {
    key: Key,
    previous: Key,
}

impl Phone {
    fn new() -> Self {
        Self {
            key: Key::new(),
            previous: Key::new(),
        }
    }

    async fn ask(&self, app: &Router, method: &str, path: &str) -> Reply {
        let proof = self.key.proof(method, path, "");
        signed(app, (method, path), &proof, "", &[]).await
    }

    async fn post_json(&self, app: &Router, path: &str, body: &Value) -> Reply {
        let body = body.to_string();
        let proof = self.key.proof("POST", path, &body);
        signed(
            app,
            ("POST", path),
            &proof,
            &body,
            &[("content-type", "application/json")],
        )
        .await
    }

    async fn post_loopback(&self, app: &Router, path: &str, body: &Value) -> Reply {
        let body = body.to_string();
        let proof = self.key.proof("POST", path, &body);
        signed_with_peer(
            app,
            ("POST", path),
            &proof,
            &body,
            &[("content-type", "application/json")],
            Some(std::net::SocketAddr::from(([127, 0, 0, 1], 43210))),
        )
        .await
    }

    fn opening(&self) -> String {
        let link = json!({
            "aud": ORIGIN, "iat": chrono::Utc::now().timestamp(),
            "new_key_thumbprint": self.key.thumbprint,
        });
        let link = self.previous.sign("adk-link+jwt", link);
        json!({"device_name": "시험용 폰", "link_proof": link}).to_string()
    }

    async fn open(&self, app: &Router) -> Reply {
        let body = self.opening();
        let proof = self.key.proof("POST", OPEN, &body);
        signed(app, ("POST", OPEN), &proof, &body, &[]).await
    }

    async fn connect(&self, rig: &Rig, app: &Router) -> Value {
        let opened = self.open(app).await;
        assert_eq!(opened.status, 201, "{}", opened.body);
        let claim = claim_path(&opened);
        self.dm_sent(app, &claim).await;
        rig.press(&rig.buttons()[0], OWNER, false).await;
        let connected = self.ask(app, "POST", &claim).await;
        assert_eq!(connected.status, 200, "{}", connected.body);
        connected.body["device"]["device_id"].clone()
    }

    async fn dm_sent(&self, app: &Router, claim: &str) -> Value {
        let settled = poll_within(
            async || {
                let seen = self.ask(app, "POST", claim).await;
                match (
                    seen.status.as_u16(),
                    seen.body["pairing"]["dm_state"].as_str(),
                ) {
                    (202, Some("sent")) => Ok(seen.body["pairing"].clone()),
                    _ => Err(seen.body.to_string()),
                }
            },
            WAIT_CAP,
            "phone pairing DM",
        );
        settled.await.unwrap()
    }
}

fn claim_path(opened: &Reply) -> String {
    let id = opened.body["pairing"]["pairing_id"].as_str().unwrap();
    format!("{OPEN}/{id}/claim")
}

async fn signed(
    app: &Router,
    (method, path): (&str, &str),
    proof: &str,
    body: &str,
    extra: &[(&str, &str)],
) -> Reply {
    signed_with_peer(app, (method, path), proof, body, extra, None).await
}

async fn signed_with_peer(
    app: &Router,
    (method, path): (&str, &str),
    proof: &str,
    body: &str,
    extra: &[(&str, &str)],
    peer: Option<std::net::SocketAddr>,
) -> Reply {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in [("dpop", proof)].iter().chain(extra) {
        request = request.header(*name, *value);
    }
    let mut request = request.body(Body::from(body.to_string())).unwrap();
    if let Some(addr) = peer {
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(addr));
    }
    let response = app.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1 << 20).await.unwrap();
    Reply {
        status: parts.status,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        headers: parts.headers,
    }
}

fn refused(reply: &Reply) -> (u16, &str) {
    (reply.status.as_u16(), reply.reason())
}

impl Rig {
    fn servers(&self, link_required: bool) -> (Router, Router) {
        let public_origin = Some(ORIGIN.to_string());
        let mobile = MobileConfig {
            public_origin,
            link_required,
            ..Default::default()
        };
        let server = self.api_with(Some(OWNER), mobile);
        (Router::new().nest("/api", server.clone()), server)
    }
}

async fn relay(server: &Router, method: &str, path: &str) -> Value {
    let reply = http(
        server,
        (method, &format!("{RELAY}/{path}")),
        "",
        Value::Null,
    )
    .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.body
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mobile_pairing_dm_is_claimed_after_a_concurrent_reader_releases_it_pg() {
    use crate::db::user_sessions::{PairingFor, Secret, claim_dm};

    let rig = Rig::new().await;
    let (app, _) = rig.servers(false);
    let opened = Phone::new().open(&app).await;
    assert_eq!(opened.status, 201);
    let id: Uuid = serde_json::from_value(opened.body["pairing"]["pairing_id"].clone()).unwrap();
    let mut reader = rig.pool.begin().await.unwrap();
    sqlx::query("SELECT pairing_id FROM mobile_pairings WHERE pairing_id = $1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    let button = Secret::generate();
    let pool = rig.pool.clone();
    let claim = claim_dm(
        &pool,
        PairingFor::Mobile,
        id,
        discord_mock::BOT_ID,
        &button.hash,
    );
    tokio::pin!(claim);
    let waiting = poll_within(
        async || {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
                 AND transactionid IN (SELECT transactionid FROM pg_locks WHERE pid = pg_backend_pid()))",
            )
            .fetch_one(&mut *reader)
            .await
            .unwrap();
            blocked
                .then_some(())
                .ok_or_else(|| "no waiting sender".to_owned())
        },
        WAIT_CAP,
        "mobile pairing row lock",
    );
    tokio::select! {
        result = waiting => result.unwrap(),
        result = &mut claim => {
            result.unwrap();
            panic!("DM claim skipped the locked pairing");
        }
    }
    reader.commit().await.unwrap();
    let claimed = await_within(claim, WAIT_CAP).await.unwrap().unwrap();
    assert_eq!(claimed.pairing_id, id);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_pairing_dm_follows_the_decision_dm_bot_and_loses_its_buttons_on_expiry_pg() {
    let rig = Rig::new().await;
    let (app, server) = rig.servers(false);
    rig.ask_with(json!({"recipient": {"dm_only": OWNER.to_string()}}))
        .await;
    rig.sweep().await;
    assert_eq!(rig.mock.lock().unwrap().dm_cards.len(), 1);
    let others = [
        rig.bot(discord_mock::BOT_ID + 1).await,
        rig.bot(discord_mock::BOT_ID + 2).await,
    ];

    rig.open(&server).await;
    assert_eq!(Phone::new().open(&app).await.status, 201);
    for other in &others {
        rig.pairing_turn(&rig.registry, other).await;
    }
    assert_eq!(rig.mock.lock().unwrap().dms, Vec::<Value>::new());
    let (registry, node) = rig.node().await;
    tokio::join!(
        rig.pairing_turn(&rig.registry, &rig.shared),
        rig.pairing_turn(&registry, &node)
    );
    assert_eq!(rig.mock.lock().unwrap().dms.len(), 2);

    rig.mock.lock().unwrap().dm_edits.clear();
    rig.sql("UPDATE user_session_pairings SET expires_at = NOW()")
        .await;
    rig.sql("UPDATE mobile_pairings SET expires_at = NOW()")
        .await;
    for other in &others {
        rig.pairing_turn(&rig.registry, other).await;
    }
    assert_eq!(rig.mock.lock().unwrap().dm_edits, Vec::<Value>::new());
    for _ in 0..2 {
        tokio::join!(
            rig.pairing_turn(&rig.registry, &rig.shared),
            rig.pairing_turn(&registry, &node)
        );
    }
    {
        let forum = rig.mock.lock().unwrap();
        assert_eq!(forum.dms.len(), 2);
        assert_eq!(forum.dm_edits.len(), 2);
        for edit in &forum.dm_edits {
            assert!(edit["content"].as_str().unwrap().contains("시간이 지난"));
            assert_eq!(edit["components"], json!([]));
        }
    }
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_pairing_dm_comes_from_the_bot_of_the_ops_alert_decision_agent_pg() {
    let rig = Rig::with_env_lock().await;
    let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let mut config = crate::config::Config::default();
    let workspace = crate::config::WorkspaceConfig {
        decision_agent: "asker".into(),
        ops_alerts: true,
        ..Default::default()
    };
    config.workspaces.insert("lab".into(), workspace);
    crate::config_live_reload::install(config);
    let (app, server) = rig.servers(false);
    let other = rig.bot(discord_mock::BOT_ID + 1).await;
    rig.registry.register("codex".into(), other.clone()).await;

    rig.open(&server).await;
    rig.pairing_turn(&rig.registry, &other).await;
    assert_eq!(rig.mock.lock().unwrap().dms, Vec::<Value>::new());
    rig.pairing_turn(&rig.registry, &rig.shared).await;
    assert_eq!(rig.mock.lock().unwrap().dms.len(), 1);
    rig.ask_with(json!({"recipient": {"dm_only": OWNER.to_string()}}))
        .await;
    rig.sweep().await;
    assert_eq!(rig.mock.lock().unwrap().dm_cards.len(), 1);

    rig.sql(
        "UPDATE agents SET provider = 'codex', discord_channel_cdx = discord_channel_id,
             discord_channel_cc = NULL",
    )
    .await;
    assert_eq!(Phone::new().open(&app).await.status, 201);
    rig.pairing_turn(&rig.registry, &rig.shared).await;
    assert_eq!(rig.mock.lock().unwrap().dms.len(), 1);
    rig.pairing_turn(&rig.registry, &other).await;
    assert_eq!(rig.mock.lock().unwrap().dms.len(), 2);
    drop(live);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_pairing_dm_comes_from_the_default_ai_bot_without_an_ops_alert_workspace_pg() {
    let rig = Rig::with_env_lock().await;
    let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    crate::config_live_reload::install(crate::config::Config::default());
    let (_, server) = rig.servers(false);
    let other = rig.bot(discord_mock::BOT_ID + 1).await;
    rig.registry.register("codex".into(), other.clone()).await;

    rig.open(&server).await;
    rig.pairing_turn(&rig.registry, &other).await;
    assert_eq!(rig.mock.lock().unwrap().dms, Vec::<Value>::new());
    rig.pairing_turn(&rig.registry, &rig.shared).await;
    assert_eq!(rig.mock.lock().unwrap().dms.len(), 1);
    drop(live);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_pairing_dm_comes_from_the_first_registered_ai_when_no_default_is_written_pg() {
    use crate::config::DiscordConfig;

    let rig = Rig::with_env_lock().await;
    let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let (_, server) = rig.servers(false);
    for (registered, switchable, sender) in [
        (&["codex"][..], &[][..], "codex"),
        (&["antigravity"][..], &[][..], "antigravity"),
        (&["antigravity", "codex"][..], &[][..], "codex"),
        (
            &["codex", "antigravity", "claude"][..],
            &["asker"][..],
            "claude",
        ),
    ] {
        let channels: serde_json::Map<_, _> = registered
            .iter()
            .map(|ai| (ai.to_string(), json!({"id": CHANNEL.to_string()})))
            .collect();
        let slots: serde_json::Map<_, _> = DiscordConfig::PROVIDER_SLOTS
            .into_iter()
            .zip(registered)
            .map(|(slot, ai)| (slot.to_string(), json!({"provider": ai})))
            .collect();
        let config = serde_json::from_value(json!({
            "server": {},
            "discord": {"bots": slots, "channel_ai_switch": switchable},
            "agents": [{"id": "asker", "name": "Asker", "channels": channels}],
        }));
        crate::config_live_reload::install(config.unwrap());
        let registry = crate::services::chat::outbound::registry::new_registry();
        let mut bots = Vec::new();
        for (id, ai) in (discord_mock::BOT_ID..).zip(registered) {
            let bot = rig.bot(id).await;
            registry.register(ai.to_string(), bot.clone()).await;
            bots.push((*ai, bot));
        }
        rig.mock.lock().unwrap().dms.clear();
        rig.sql("DELETE FROM user_session_pairings").await;

        rig.open(&server).await;
        for (ai, bot) in &bots {
            let before = rig.mock.lock().unwrap().dms.len();
            rig.pairing_turn(&registry, bot).await;
            rig.pairing_turn(&registry, bot).await;
            let sent = rig.mock.lock().unwrap().dms.len() - before;
            assert_eq!(sent, usize::from(*ai == sender), "{registered:?} {ai}");
        }
    }
    drop(live);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mobile_device_connects_once_by_dm_and_only_its_own_fresh_signature_is_accepted_pg() {
    let rig = Rig::new().await;
    let (app, server) = rig.servers(false);
    rig.start_bot();
    let (phone, stranger) = (Phone::new(), Phone::new());

    let closed = Router::new().nest("/api", rig.api(Some(OWNER)));
    assert_eq!(
        refused(&phone.open(&closed).await),
        (503, "mobile_not_open")
    );
    assert_eq!(
        refused(&phone.ask(&app, "GET", DEVICE).await),
        (401, "device_unknown")
    );

    let opened = phone.open(&app).await;
    assert_eq!(opened.status, 201, "{}", opened.body);
    let claim = claim_path(&opened);
    let (again, pairing) = tokio::join!(phone.open(&app), phone.dm_sent(&app, &claim));
    assert_eq!(again.status, 200);
    assert_eq!(
        again.body["pairing"]["pairing_id"],
        opened.body["pairing"]["pairing_id"]
    );
    let dm = rig.mock.lock().unwrap().dms.last().unwrap().clone();
    let text = dm["content"].as_str().unwrap();
    assert!(text.contains("시험용 폰"), "{text}");
    assert!(text.contains(pairing["display_code"].as_str().unwrap()));
    assert_eq!(
        refused(&stranger.ask(&app, "POST", &claim).await),
        (404, "pairing_not_found")
    );
    let approve = &rig.buttons()[0];
    rig.press(approve, STRANGER, false).await;
    assert_eq!(phone.ask(&app, "POST", &claim).await.status, 202);
    rig.press(approve, OWNER, false).await;
    let (one, two) = tokio::join!(
        phone.ask(&app, "POST", &claim),
        phone.ask(&app, "POST", &claim)
    );
    assert_eq!((one.status, two.status), (StatusCode::OK, StatusCode::OK));
    assert_eq!(one.body, two.body);
    assert_eq!(one.body["features"]["cards"], false);
    assert_eq!(rig.mock.lock().unwrap().dms.len(), 1);
    let owner = rig.login(&server).await;
    let devices = http(&server, ("GET", "/mobile/v2/devices"), &owner, Value::Null).await;
    assert_eq!(devices.status, 200);
    let listed = devices.body["devices"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["device_id"], one.body["device"]["device_id"]);

    let proof = phone.key.proof("GET", DEVICE, "");
    let first = signed(&app, ("GET", DEVICE), &proof, "", &[]).await;
    assert_eq!(first.body["device"]["linked"], true);
    assert_eq!(first.headers["cache-control"], "no-store");
    let replayed = signed(&app, ("GET", DEVICE), &proof, "", &[]).await;
    assert_eq!(refused(&replayed), (401, "proof_reused"));
    let proof = phone.key.proof("DELETE", DEVICE, "");
    let changed = signed(&app, ("DELETE", DEVICE), &proof, "{}", &[]).await;
    assert_eq!(refused(&changed), (401, "body_mismatch"));
    let unsigned = signed(&app, ("DELETE", DEVICE), "", "", &[]).await;
    assert_eq!(refused(&unsigned), (401, "invalid_proof"));
    for name in ["x-agent-id", "x-channel-id", "cookie", "authorization"] {
        let proof = phone.key.proof("DELETE", DEVICE, "");
        let agent = signed(&app, ("DELETE", DEVICE), &proof, "", &[(name, "asker")]).await;
        assert_eq!(refused(&agent), (403, "agent_request"), "{name}");
    }
    assert_eq!(phone.ask(&app, "GET", DEVICE).await.status, 200);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mobile_device_revoked_from_any_side_stays_out_of_both_roads_after_restart_pg() {
    let rig = Rig::new().await;
    let (app, server) = rig.servers(false);
    rig.start_bot();
    let unlinked = Key::new().thumbprint;
    let unknown = format!("keys/{unlinked}");
    let answer = relay(&server, "GET", &unknown).await;
    assert_eq!(
        answer,
        json!({"allow": true, "state": "unlinked", "device_id": null})
    );

    let phones = [Phone::new(), Phone::new(), Phone::new()];
    let mut ids = Vec::new();
    for phone in &phones {
        ids.push(phone.connect(&rig, &app).await);
        let key = format!("keys/{}", phone.previous.thumbprint);
        let answer = relay(&server, "GET", &key).await;
        assert_eq!(
            (&answer["allow"], &answer["state"]),
            (&json!(true), &json!("linked"))
        );
    }
    let limited = Phone::new().open(&app).await;
    assert_eq!(refused(&limited), (429, "pairing_rate_limited"));
    assert!(limited.headers.contains_key("retry-after"));

    let by_app = phones[0].ask(&app, "DELETE", DEVICE).await;
    assert_eq!(by_app.body, json!({"revoked": true, "device_id": ids[0]}));
    let key = format!("keys/{}/revoke", phones[1].previous.thumbprint);
    let by_relay = relay(&server, "POST", &key).await;
    assert_eq!(by_relay, json!({"revoked": true, "device_id": ids[1]}));
    let owner = rig.login(&server).await;
    let path = format!("/mobile/v2/devices/{}", ids[2].as_str().unwrap());
    let anyone = http(&server, ("DELETE", &path), "", Value::Null).await;
    assert_eq!(refused(&anyone), (403, "user_session_required"));
    let devices = http(&server, ("GET", "/mobile/v2/devices"), &owner, Value::Null).await;
    assert_eq!(devices.body["devices"].as_array().unwrap().len(), 1);
    assert_eq!(devices.body["devices"][0]["device_id"], ids[2]);
    let by_owner = http(&server, ("DELETE", &path), &owner, Value::Null).await;
    assert_eq!(by_owner.body, json!({"revoked": true, "device_id": ids[2]}));

    let (app, server) = rig.servers(true);
    let listed = relay(&server, "GET", "revocations").await;
    assert_eq!(listed["link_required"], true);
    assert_eq!(listed["linked"], json!([]));
    for phone in &phones {
        assert_eq!(
            refused(&phone.ask(&app, "GET", DEVICE).await),
            (401, "device_revoked")
        );
        assert_eq!(refused(&phone.open(&app).await), (409, "key_ended"));
        let key = &phone.previous.thumbprint;
        let answer = relay(&server, "GET", &format!("keys/{key}")).await;
        assert_eq!(
            (&answer["allow"], &answer["state"]),
            (&json!(false), &json!("revoked"))
        );
        assert!(listed["ended"].as_array().unwrap().contains(&json!(key)));
    }
    assert_eq!(relay(&server, "GET", &unknown).await["allow"], false);
    let path = format!("{RELAY}/{unknown}");
    assert_eq!(
        signed(&server, ("GET", &path), "", "", &[]).await.status,
        401
    );
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mobile_device_request_covers_its_query_and_is_looked_up_and_limited_first_pg() {
    let rig = Rig::new().await;
    let (app, _) = rig.servers(false);
    rig.start_bot();
    let (phone, stranger) = (Phone::new(), Phone::new());
    assert_eq!(
        refused(&stranger.ask(&app, "GET", DEVICE).await),
        (401, "device_unknown")
    );
    assert_eq!(
        rig.count("SELECT COUNT(*) FROM mobile_request_proofs")
            .await,
        0
    );

    phone.connect(&rig, &app).await;
    let asked = format!("{DEVICE}?a=1&b=2");
    let own = phone.ask(&app, "GET", &asked).await;
    assert_eq!(own.status, 200, "{}", own.body);
    assert_eq!(own.body["features"]["signed_query"], true);
    for path in [
        "",
        "?",
        "?a=1",
        "?b=2&a=1",
        "?a=1&b=3",
        "?a=1&b=2&c=3",
        "?a=1&b=%32",
    ] {
        let proof = phone.key.proof("GET", &asked, "");
        let path = format!("{DEVICE}{path}");
        let changed = signed(&app, ("GET", &path), &proof, "", &[]).await;
        assert_eq!(refused(&changed), (401, "invalid_proof"), "{path}");
    }

    let mut limited = phone.ask(&app, "GET", DEVICE).await;
    for _ in 0..240 {
        if limited.status == 429 {
            break;
        }
        limited = phone.ask(&app, "GET", DEVICE).await;
    }
    assert_eq!(refused(&limited), (429, "device_rate_limited"));
    assert!(limited.headers.contains_key("retry-after"));
    rig.close().await;
}

const READS: [(&str, &str); 6] = [
    ("GET", "/api/agents?last_talk=1"),
    ("GET", "/api/agents/asker/turn"),
    (
        "GET",
        "/api/agents/asker/transcripts?limit=1&events=summary",
    ),
    ("GET", "/api/agents/asker/transcripts/phone-turn"),
    ("GET", "/api/agents/asker/transcripts/live"),
    ("POST", "/api/auth/ws-ticket"),
];

const UNLISTED: [(&str, &str); 15] = [
    ("GET", "/"),
    ("GET", "/index.html"),
    ("GET", "/api/missing"),
    ("GET", "/api/settings"),
    ("GET", "/api/agents/asker"),
    ("GET", "/api/agents/"),
    ("GET", "/api//agents"),
    ("GET", "/api/%61gents"),
    ("GET", "/api/agents/../agents"),
    ("HEAD", "/api/agents"),
    ("POST", "/api/agents"),
    ("POST", "/ws"),
    ("POST", "/hooks/claude/Stop"),
    ("POST", "/api/agents/asker/turn/deliver"),
    ("GET", "/api/mobile/v2/device"),
];

impl Rig {
    fn listeners(&self, token: Option<&str>, access: &str) -> (Router, Router) {
        self.listeners_on(token, access, None)
    }

    fn listeners_on(
        &self,
        token: Option<&str>,
        access: &str,
        registry: Option<Arc<HealthRegistry>>,
    ) -> (Router, Router) {
        let mut config = crate::config::Config::default();
        config.server.auth_token = token.map(str::to_string);
        config.discord.owner_id = Some(OWNER);
        config.mobile = serde_json::from_value(json!({
            "public_origin": ORIGIN, "link_required": true, "listen_port": 8792, "access": access,
        }))
        .unwrap();
        crate::config::validate_config(&config).unwrap();
        let events = crate::eventbus::new_broadcast();
        let pool = self.pool.clone();
        let (usual, devices) = crate::server::routes::listeners_with_pg_on(
            config.clone(),
            events.clone(),
            registry.clone(),
            pool.clone(),
        );
        config.mobile.listen_port = None;
        let unset = crate::server::routes::listeners_with_pg_on(config, events, registry, pool);
        assert!(unset.1.is_none());
        (usual, devices.unwrap())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_port_opens_seven_addresses_and_only_to_a_connected_signature_pg() {
    let rig = Rig::new().await;
    let (app, server) = rig.servers(false);
    rig.start_bot();
    let (phone, stranger) = (Phone::new(), Phone::new());
    phone.connect(&rig, &app).await;
    let cookie = rig.login(&server).await;
    rig.sql(
        "INSERT INTO session_transcripts (turn_id, channel_id, agent_id, user_message)
         VALUES ('phone-turn', '42', 'asker', 'hello')",
    )
    .await;

    for token in [None, Some("dashboard-fixture")] {
        let (usual, port) = rig.listeners(token, "read");
        let (_, closed) = rig.listeners(token, "none");
        for (method, path) in READS.into_iter().chain(UNLISTED) {
            for app in [&port, &closed] {
                for extra in [
                    &[][..],
                    &[("host", "localhost"), ("origin", "https://localhost")][..],
                ] {
                    let bare = signed(app, (method, path), "", "", extra).await;
                    assert_eq!(bare.status, 401, "{token:?} {method} {path}");
                }
                for held in [
                    ("authorization", "Bearer dashboard-fixture"),
                    ("cookie", cookie.as_str()),
                    ("x-agent-id", "asker"),
                ] {
                    let other = signed(app, (method, path), "", "", &[held]).await;
                    assert_eq!(other.status, 403, "{token:?} {method} {path} {held:?}");
                }
            }
        }
        for (method, path) in READS {
            let read = phone.ask(&port, method, path).await;
            assert_eq!(read.status, 200, "{method} {path}: {}", read.body);
            assert_eq!(read.headers["cache-control"], "private, no-store");
            if path == "/api/agents?last_talk=1" {
                assert!(
                    read.body["agents"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|agent| agent["id"] == "asker"),
                    "{}",
                    read.body
                );
            } else if path == "/api/agents/asker/turn" {
                assert_eq!(read.body["agent_id"], "asker", "{}", read.body);
            } else if path == "/api/agents/asker/transcripts/phone-turn" {
                assert_eq!(read.body["user_message"], "hello", "{}", read.body);
            }
            assert_eq!(
                refused(&phone.ask(&closed, method, path).await),
                (403, "device_route_not_allowed")
            );
            assert_eq!(
                refused(&stranger.ask(&port, method, path).await),
                (401, "device_unknown")
            );
        }
        for (method, path) in UNLISTED {
            let unlisted = phone.ask(&port, method, path).await;
            assert_eq!(unlisted.status, 403, "{method} {path}");
        }

        let agents = READS[0].1;
        let proof = phone.key.proof("GET", agents, "");
        let forwarded = [("x-agentdesk-forwarded-by", "other")];
        let forwarded = signed(&port, ("GET", agents), &proof, "", &forwarded).await;
        assert_eq!(refused(&forwarded), (403, "device_route_not_allowed"));
        let proof = phone.key.proof("GET", agents, "");
        for (method, path, body, reason) in [
            ("GET", "/api/agents?last_talk=0", "", "invalid_proof"),
            ("GET", "/api/agents", "", "invalid_proof"),
            ("POST", agents, "", "invalid_proof"),
            ("GET", agents, "{}", "body_mismatch"),
        ] {
            let changed = signed(&port, (method, path), &proof, body, &[]).await;
            assert_eq!(refused(&changed), (401, reason), "{method} {path} {body}");
        }
        assert_eq!(
            signed(&port, ("GET", agents), &proof, "", &[]).await.status,
            200
        );
        let (_, other_server) = rig.listeners(token, "read");
        for app in [&port, &other_server] {
            let again = signed(app, ("GET", agents), &proof, "", &[]).await;
            assert_eq!(refused(&again), (401, "proof_reused"));
        }

        let host = [("host", "localhost")];
        let usual_proof = phone.key.proof("GET", agents, "");
        let unsigned = signed(&usual, ("GET", agents), &usual_proof, "", &host).await;
        let expected = if token.is_some() { 401 } else { 200 };
        assert_eq!(
            unsigned.status, expected,
            "the usual port ignores a signature"
        );
        let dashboard = http(&usual, ("GET", agents), &cookie, Value::Null).await;
        assert_eq!(dashboard.status, 200);
        let session = http(&usual, ("GET", "/api/user-session"), &cookie, Value::Null).await;
        assert_eq!(session.body["authenticated"], true);
    }

    let (_, port) = rig.listeners(None, "read");
    for (ended, reason) in [
        (
            "UPDATE mobile_devices SET expires_at = NOW()",
            "device_expired",
        ),
        (
            "UPDATE mobile_devices SET revoked_at = NOW()",
            "device_revoked",
        ),
    ] {
        rig.sql(ended).await;
        for (method, path) in READS {
            assert_eq!(
                refused(&phone.ask(&port, method, path).await),
                (401, reason),
                "{method} {path}"
            );
        }
    }
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_ticket_keeps_its_limits_on_either_port_pg() {
    use futures::StreamExt;
    use tokio_tungstenite::{connect_async, tungstenite::Error};

    let rig = Rig::new().await;
    let (app, _) = rig.servers(false);
    rig.start_bot();
    let phone = Phone::new();
    phone.connect(&rig, &app).await;
    for token in [None, Some("dashboard-fixture")] {
        let (usual, port) = rig.listeners(token, "read");
        let mut urls = Vec::new();
        for app in [&port, &usual] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            urls.push(format!("ws://{}/ws", listener.local_addr().unwrap()));
            let app = app.clone();
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        }
        let ticket = async || {
            let issued = phone.ask(&port, "POST", "/api/auth/ws-ticket").await;
            issued.body["ticket"].as_str().unwrap().to_string()
        };
        let status = async |url: &str| match connect_async(url).await {
            Ok((socket, _)) => Ok(socket),
            Err(Error::Http(refused)) => Err(refused.status().as_u16()),
            Err(error) => panic!("{error}"),
        };
        assert_eq!(status(&urls[0]).await.err(), Some(401));
        let expected = token.map(|_| 401);
        assert_eq!(status(&urls[1]).await.err(), expected, "{token:?}");
        let origin = "http://localhost";
        let browser = [
            ("host", "localhost"),
            ("origin", origin),
            ("authorization", "Bearer dashboard-fixture"),
        ];
        let browser = signed(&usual, ("POST", "/api/auth/ws-ticket"), "", "", &browser).await;
        let browser = browser.body["ticket"].as_str().unwrap();
        let browser = status(&format!("{}?ticket={browser}", urls[0])).await;
        assert_eq!(browser.err(), Some(401));

        let mut open = Vec::new();
        for url in [&urls[0], &urls[1], &urls[0], &urls[1]] {
            let url = format!("{url}?ticket={}", ticket().await);
            open.push(status(&url).await.unwrap());
            assert_eq!(status(&url).await.err(), Some(401));
        }
        for url in &urls {
            let url = format!("{url}?ticket={}", ticket().await);
            assert_eq!(status(&url).await.err(), Some(429));
        }
        for socket in &mut open {
            let first = socket.next().await.unwrap().unwrap();
            assert!(first.to_text().unwrap().contains("connected"));
        }
    }
    rig.close().await;
}

fn install_asker_config() {
    let mut config = crate::config::Config::default();
    config.agents = serde_json::from_value(json!([{
        "id": "asker",
        "name": "asker",
        "provider": "claude",
        "channels": {"claude": {"id": CHANNEL.to_string()}}
    }]))
    .unwrap();
    crate::config_live_reload::install(config);
}

async fn prepare_owner_channel(
    rig: &Rig,
) -> (
    crate::services::chat::status::HostedReadyChannel,
    Option<Arc<dyn Fn() + Send + Sync>>,
) {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    use crate::services::turn_orchestrator::QueuePersistenceContext;

    rig.shared
        .http
        .cached_bot_token
        .set("test-token".into())
        .ok();
    let hosted = crate::services::chat::status::HostedReadyChannel::claude(CHANNEL);
    let generation = crate::services::chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "1").unwrap();
    let id = ChannelId::new(CHANNEL);
    crate::services::chat::host_defer_gate::tests::map_channel(&rig.shared, id, "phone-test").await;
    crate::services::chat::status::end_turn(&rig.shared, CHANNEL).await;
    let previous = set_owner_wake_for_tests(id, Some(Arc::new(|| {})));
    let mailbox = rig.shared.mailbox(id);
    let hashes = rig
        .registry
        .registered_token_hashes(&ProviderKind::Claude)
        .await;
    let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, &hashes[0], None);
    mailbox.v2_ensure_channel(&persistence, id).await.unwrap();
    (hosted, previous)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_cannot_send_to_a_channel_outside_the_agent_pg() {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;

    let rig = Rig::with_env_lock().await;
    let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    install_asker_config();
    let (app, _) = rig.servers(false);
    rig.start_bot();
    let phone = Phone::new();
    phone.connect(&rig, &app).await;
    let (hosted, previous) = prepare_owner_channel(&rig).await;
    let (_, talk) = rig.listeners_on(
        Some("dashboard-fixture"),
        "talk",
        Some(rig.registry.clone()),
    );

    let outside = phone
        .post_json(
            &talk,
            "/api/agents/asker/turn/deliver",
            &json!({
                "text": "outside",
                "author_discord_user_id": OWNER.to_string(),
                "channel_id": (CHANNEL + 999).to_string(),
                "origin_id": "phone-outside-1",
            }),
        )
        .await;
    assert_eq!(outside.status, 403, "{}", outside.body);
    assert_eq!(
        rig.count("SELECT COUNT(*) FROM imsg_reply_obligations")
            .await,
        0
    );

    let missing = phone
        .post_json(
            &talk,
            "/api/agents/missing-agent/turn/deliver",
            &json!({
                "text": "hello",
                "author_discord_user_id": OWNER.to_string(),
                "origin_id": "phone-missing-1",
            }),
        )
        .await;
    assert_eq!(missing.status, 404, "{}", missing.body);

    drop(hosted);
    set_owner_wake_for_tests(ChannelId::new(CHANNEL), previous);
    drop(live);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_message_author_is_the_signed_user_pg() {
    use crate::db::postgres::shared_config::{Setting, insert_choice};
    use crate::domain::ids::ChannelId;
    use crate::services::chat::button_cards::fixtures::permission_prompt;
    use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;

    let rig = Rig::with_env_lock().await;
    let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    install_asker_config();
    let (app, _) = rig.servers(false);
    rig.start_bot();
    let phone = Phone::new();
    phone.connect(&rig, &app).await;
    let (hosted, previous) = prepare_owner_channel(&rig).await;
    let (_, talk) = rig.listeners_on(
        Some("dashboard-fixture"),
        "talk",
        Some(rig.registry.clone()),
    );

    let wrong_author = phone
        .post_json(
            &talk,
            "/api/agents/asker/turn/deliver",
            &json!({
                "text": "impersonated",
                "author_discord_user_id": STRANGER.to_string(),
                "origin_id": "phone-wrong-author",
            }),
        )
        .await;
    assert_eq!(wrong_author.status, 403, "{}", wrong_author.body);
    assert_eq!(wrong_author.body["error"], "author_mismatch");

    for missing_origin in [
        json!({"text": "no origin", "author_discord_user_id": OWNER.to_string()}),
        json!({"text": "blank origin", "author_discord_user_id": OWNER.to_string(), "origin_id": "   "}),
    ] {
        let reply = phone
            .post_json(&talk, "/api/agents/asker/turn/deliver", &missing_origin)
            .await;
        assert_eq!(reply.status, 400, "{}", reply.body);
        assert_eq!(reply.body["error"], "origin_id_required");
    }

    for reserved in [
        "handoff",
        "a2ui_card",
        "decision",
        "imessage",
        "routine-runtime",
    ] {
        let reply = phone
            .post_json(
                &talk,
                "/api/agents/asker/turn/deliver",
                &json!({
                    "text": "special source",
                    "author_discord_user_id": OWNER.to_string(),
                    "source": reserved,
                    "origin_id": format!("phone-src-{reserved}"),
                }),
            )
            .await;
        assert_eq!(reply.status, 403, "{reserved}: {}", reply.body);
        assert_eq!(reply.body["error"], "source_not_allowed");
    }

    let perm_nonce = Uuid::new_v4().simple().to_string();
    let trust_nonce = Uuid::new_v4().simple().to_string();
    let opened = Uuid::new_v4();
    let perm_card = json!({
        "boot": opened,
        "provider": "claude",
        "bot": rig.shared.token_hash,
        "nonce": perm_nonce,
        "opened": opened,
        "guild": GUILD,
        "channel": CHANNEL,
        "message": 41,
        "state": "open",
        "revision": 1,
        "shown": 1,
        "tool_permission": true,
        "deadline": chrono::Utc::now() + chrono::TimeDelta::minutes(10),
        "prompt": permission_prompt("Claude Bash\necho hi"),
    });
    let trust_card = json!({
        "boot": opened,
        "provider": "claude",
        "bot": rig.shared.token_hash,
        "nonce": trust_nonce,
        "opened": opened,
        "guild": GUILD,
        "channel": CHANNEL,
        "message": 42,
        "state": "open",
        "revision": 1,
        "shown": 1,
        "tool_permission": true,
        "prompt": {"title": "Claude 권한 요청", "text": "폴더 신뢰", "choices": ["trust", "deny"]},
    });
    insert_choice(&rig.pool, &perm_nonce, &perm_card.to_string())
        .await
        .unwrap();
    insert_choice(&rig.pool, &trust_nonce, &trust_card.to_string())
        .await
        .unwrap();

    let decision_origin = format!("decision:{}", Uuid::new_v4());
    let result_origin = format!("decision-result:{}", Uuid::new_v4());
    for (origin, expected_error) in [
        (
            "a2ui:0123456789abcdef0123456789abcdef:r1:0",
            "origin_id_reserved",
        ),
        (
            "a2ui-retained:0123456789abcdef0123456789abcdef:r1:0",
            "origin_id_reserved",
        ),
        (
            "a2ui-modal:0123456789abcdef0123456789abcdef:r1:0",
            "origin_id_reserved",
        ),
        ("handoff:1", "origin_id_reserved"),
        (result_origin.as_str(), "origin_id_reserved"),
        ("dlg-wake:1", "origin_id_reserved"),
        ("project-run:test:1", "origin_id_reserved"),
        ("dlg:1:abc:w", "origin_id_reserved"),
        (decision_origin.as_str(), "decision_source_not_allowed"),
    ] {
        let reply = phone
            .post_json(
                &talk,
                "/api/agents/asker/turn/deliver",
                &json!({
                    "text": "reserved origin",
                    "author_discord_user_id": OWNER.to_string(),
                    "origin_id": origin,
                }),
            )
            .await;
        assert_eq!(reply.status, 400, "{origin}: {}", reply.body);
        assert_eq!(
            reply.body["error"], expected_error,
            "{origin}: {}",
            reply.body
        );
    }

    for (idx, text) in [(1, "!allowall"), (2, "trust")] {
        let sent = phone
            .post_json(
                &talk,
                "/api/agents/asker/turn/deliver",
                &json!({
                    "text": text,
                    "author_discord_user_id": OWNER.to_string(),
                    "source": "custom-client",
                    "origin_id": format!("phone-text-{idx}"),
                }),
            )
            .await;
        assert_eq!(sent.status, 200, "{}", sent.body);
    }

    let mailbox = rig.shared.mailbox(ChannelId::new(CHANNEL));
    let state = mailbox
        .v2_request(|owner| owner.as_ref().unwrap().json())
        .await
        .unwrap();
    let mut origins = Vec::new();
    for binding in state["admission_binds"].as_array().unwrap() {
        let context = &binding["context"];
        assert_eq!(context["original"]["author_id"], OWNER);
        let execution = &context["execution"];
        assert_eq!(execution["request_owner"], OWNER);
        assert_eq!(execution["source"], "phone");
        let human = &execution["metadata"]["human_input"];
        assert_eq!(human["source"], "phone");
        assert_eq!(human["author_discord_user_id"], OWNER.to_string());
        origins.push(human["origin_id"].as_str().unwrap());
    }
    origins.sort_unstable();
    assert_eq!(origins, ["phone-text-1", "phone-text-2"]);
    for nonce in [&perm_nonce, &trust_nonce] {
        let raw = Setting("session_choice", nonce)
            .read(&rig.pool)
            .await
            .unwrap()
            .unwrap();
        let stored: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(stored["state"], "open");
        assert!(stored.get("answered_by").is_none_or(Value::is_null));
    }

    drop(hosted);
    set_owner_wake_for_tests(ChannelId::new(CHANNEL), previous);
    drop(live);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_is_never_a_local_operator_pg() {
    let rig = Rig::new().await;
    let (app, _) = rig.servers(false);
    rig.start_bot();
    let phone = Phone::new();
    phone.connect(&rig, &app).await;

    for token in [None, Some("dashboard-fixture")] {
        let (_, manage) = rig.listeners_on(token, "manage", Some(rig.registry.clone()));
        for action in ["stop", "resume"] {
            let reply = phone
                .post_loopback(
                    &manage,
                    "/api/automations/control",
                    &json!({"action": action, "scope": "all"}),
                )
                .await;
            assert_eq!(reply.status, 403, "{token:?} {action}: {}", reply.body);
            assert_eq!(reply.body["error"], "global_stop_local_operator_only");
        }
        assert!(
            crate::db::global_stop::current(&rig.pool)
                .await
                .unwrap()
                .is_none()
        );

        let listed = phone.ask(&manage, "GET", "/api/automations").await;
        assert_eq!(listed.status, 200, "{}", listed.body);
        assert!(listed.body["items"].is_array());

        let item_stop = phone
            .post_loopback(
                &manage,
                "/api/automations/control",
                &json!({"action": "stop", "scope": "item", "id": "delegation:missing"}),
            )
            .await;
        assert_eq!(item_stop.status, 404, "{}", item_stop.body);

        let mode_path = format!("/api/channels/{CHANNEL}/mode");
        let image_path = format!("/api/decision-inbox/{}/images/0", Uuid::new_v4());
        let delete_device_path = format!("/api/mobile/v2/devices/{}", Uuid::new_v4());
        for (method, path) in [
            ("GET", "/api/settings"),
            ("PUT", "/api/settings"),
            ("PATCH", "/api/settings/config"),
            ("PATCH", "/api/settings/runtime-config"),
            ("GET", "/api/agents/asker"),
            ("POST", "/api/agents"),
            ("DELETE", "/api/agents/asker"),
            ("POST", "/api/agents/asker/turn/start"),
            ("POST", mode_path.as_str()),
            ("POST", "/api/decision"),
            ("POST", "/api/decisions"),
            ("GET", "/api/routines"),
            ("POST", "/api/routines"),
            ("PATCH", "/api/routines/phone-task"),
            ("POST", "/api/routines/phone-task/pause"),
            ("POST", "/api/routines/phone-task/resume"),
            ("POST", "/api/routines/phone-task/detach"),
            ("POST", "/api/routines/phone-task/run-now"),
            ("GET", "/api/cluster/nodes"),
            ("GET", "/api/users"),
            ("GET", "/api/user-session"),
            ("GET", "/api/mobile/v2/device"),
            ("GET", "/api/mobile/v2/devices"),
            ("DELETE", delete_device_path.as_str()),
            ("POST", "/api/mobile/v2/cards/sync"),
            ("POST", "/api/mobile/v2/cards/any-card/press"),
            ("GET", "/api/mobile/v2/bridge/revocations"),
            ("GET", "/api/automations/inputs"),
            ("GET", image_path.as_str()),
        ] {
            let reply = phone.ask(&manage, method, path).await;
            assert_eq!(
                refused(&reply),
                (403, "device_route_not_allowed"),
                "{token:?} {method} {path}"
            );
        }
    }

    let (_, manage) = rig.listeners_on(None, "manage", Some(rig.registry.clone()));
    rig.sql("UPDATE dashboard_users SET role = 'member' WHERE id = 'u_owner'")
        .await;
    let non_owner = phone.ask(&manage, "GET", "/api/automations").await;
    assert_eq!(refused(&non_owner), (403, "owner_required"));
    rig.sql("UPDATE dashboard_users SET role = 'owner' WHERE id = 'u_owner'")
        .await;
    assert_eq!(
        phone.ask(&manage, "GET", "/api/automations").await.status,
        200
    );

    rig.close().await;
}

async fn talk_actions(rig: &Rig, phone: &Phone, talk: &Router) {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    use crate::services::chat::status::{claim_kinded, end_turn};
    use crate::services::turn_orchestrator::ActiveTurnKind;

    let (hosted, previous) = prepare_owner_channel(rig).await;
    let _active = claim_kinded(&rig.shared, CHANNEL, ActiveTurnKind::UserOrAgent).await;
    let valid_body = json!({
        "text": "hello from phone",
        "author_discord_user_id": OWNER.to_string(),
        "channel_id": CHANNEL.to_string(),
        "origin_id": "phone-direct-1",
    });
    let sent = phone
        .post_json(talk, "/api/agents/asker/turn/deliver", &valid_body)
        .await;
    assert_eq!(sent.status, 200, "{}", sent.body);
    assert_eq!(sent.body["delivery"], "queued", "{}", sent.body);
    assert_eq!(sent.body["channel_id"], CHANNEL.to_string());
    let replayed = phone
        .post_json(talk, "/api/agents/asker/turn/deliver", &valid_body)
        .await;
    assert_eq!(replayed.status, 200, "{}", replayed.body);
    assert_eq!(replayed.body, sent.body);
    assert_eq!(
        rig.count("SELECT COUNT(*) FROM imsg_reply_obligations")
            .await,
        1
    );

    let audits: Vec<(String, Value)> = sqlx::query_as(
        "SELECT actor, detail FROM audit_logs
         WHERE action = 'inject' AND detail->>'channel_id' = $1
         ORDER BY id",
    )
    .bind(CHANNEL.to_string())
    .fetch_all(&rig.pool)
    .await
    .unwrap();
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0].0, "api:phone", "{audits:?}");
    assert!(audits[0].1.get("auth_strength").is_none(), "{audits:?}");

    let second_body = json!({
        "text": "second from phone",
        "author_discord_user_id": OWNER.to_string(),
        "channel_id": CHANNEL.to_string(),
        "origin_id": "phone-direct-2",
    });
    let second = phone
        .post_json(talk, "/api/agents/asker/turn/deliver", &second_body)
        .await;
    assert_eq!(second.status, 200, "{}", second.body);
    assert_eq!(second.body["delivery"], "queued", "{}", second.body);

    let queued_path = format!("/api/channels/{CHANNEL}/queued-inputs");
    let queued = phone.ask(talk, "GET", &queued_path).await;
    assert_eq!(queued.status, 200, "{}", queued.body);
    assert_eq!(queued.body["count"], 2, "{}", queued.body);
    let inputs = queued.body["inputs"].as_array().unwrap();
    let first_id = inputs
        .iter()
        .find(|item| item["text"] == valid_body["text"])
        .expect("first queued input missing")["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        inputs
            .iter()
            .any(|item| item["text"] == second_body["text"]),
        "{}",
        queued.body
    );
    let cancel_path = format!("/api/channels/{CHANNEL}/queued-inputs/cancel");
    let single_cancel = phone
        .post_json(talk, &cancel_path, &json!({"message_id": first_id}))
        .await;
    assert_eq!(single_cancel.status, 200, "{}", single_cancel.body);
    let remaining = phone.ask(talk, "GET", &queued_path).await;
    assert_eq!(remaining.status, 200, "{}", remaining.body);
    assert_eq!(remaining.body["count"], 1, "{}", remaining.body);
    assert_eq!(remaining.body["inputs"][0]["text"], second_body["text"]);
    let cancelled = phone.post_json(talk, &cancel_path, &json!({})).await;
    assert_eq!(cancelled.status, 200, "{}", cancelled.body);
    let after_cancel = phone.ask(talk, "GET", &queued_path).await;
    assert_eq!(after_cancel.status, 200, "{}", after_cancel.body);
    assert_eq!(after_cancel.body["count"], 0, "{}", after_cancel.body);

    end_turn(&rig.shared, CHANNEL).await;
    let clear_path = format!("/api/channels/{CHANNEL}/clear");
    let move_input = crate::services::turn_orchestrator::native_settlement::MoveInput {
        source: "other-node".into(),
        channel: CHANNEL,
        message: 1,
        position: 0,
        count: 1,
        digest: [0; 32],
    };
    for forwarded in [
        json!({"reason": "new chat", "discord_actor": OWNER}),
        json!({"reason": "new chat", "idle_family": [CHANNEL]}),
        json!({"reason": "new chat", "cancel": (1_i64, move_input)}),
    ] {
        let refused_clear = phone.post_json(talk, &clear_path, &forwarded).await;
        assert_eq!(refused_clear.status, 409, "{}", refused_clear.body);
        assert_eq!(refused_clear.body["error"], "unverified forwarded clear");
    }
    for internal_reason in ["/node login", "/stop"] {
        let refused_clear = phone
            .post_json(
                talk,
                &clear_path,
                &json!({"reason": internal_reason, "provider": "claude"}),
            )
            .await;
        assert_eq!(
            refused_clear.status, 409,
            "{internal_reason}: {}",
            refused_clear.body
        );
        assert_eq!(
            refused_clear.body["error"], "invalid_request",
            "{internal_reason}: {}",
            refused_clear.body
        );
    }

    drop(hosted);
    let _hosting = crate::services::provider_hosting::ForcedHosting::non_terminal("claude");
    let cleared = phone
        .post_json(talk, &clear_path, &json!({"reason": "new chat"}))
        .await;
    assert_eq!(cleared.status, 200, "{}", cleared.body);
    assert_eq!(cleared.body["cleared"], true, "{}", cleared.body);

    set_owner_wake_for_tests(ChannelId::new(CHANNEL), previous);
}

async fn stop_older_channel(rig: &Rig, phone: &Phone) {
    use crate::services::chat::dl_turn_finalizer_unix_test_host::native_root_tests::restarted_stop_tests::record_reply;
    use crate::services::chat::input::test_fixture::StoredRuntime;
    use crate::services::chat::stop::codex_stop_delivery_hook_test_support::TestBindingRoot;
    use crate::services::chat::stop::codex_stop_delivery_test_support::{Case, Switch};
    use crate::services::session_host::session_fixture_tests::NODE;
    use crate::services::tui_o::turn_mode::TestConfirmation;
    let _switch = Switch::on();
    let root = tempfile::tempdir().unwrap();
    let _log = TestBindingRoot::enter(Some(root.path()));
    let case = Case::new(
        crate::services::chat::make_shared_data_for_tests_with_storage,
        &rig.pool,
        root.path(),
        ProviderKind::Claude,
        13323,
    )
    .await;
    case.append_claude_row(json!({
        "type":"assistant","uuid":"tool-a","timestamp":chrono::Utc::now(),"sessionId":"parent",
        "apiBlockIndex":0,"message":{"id":"reply","role":"assistant","content":[
            {"type":"tool_use","id":"bash","name":"Bash","input":{}}
        ]}
    }));
    case.claude_tool_hook(
        crate::services::claude_tui::hook_server::HookEventKind::PreToolUse,
        "bash",
    );
    let _registry = case.rig.register();
    let channel = case.channel.get();
    let _turns = TestConfirmation::new(channel);
    let _hosts =
        crate::config::session_hosts::force_for_test(Some(NODE), &[(channel, NODE)]).with_screen();
    let key: String = sqlx::query_scalar("UPDATE sessions SET status='turn_active', agent_id='asker', claude_session_id='parent', active_turn_nonce='turn-nonce', last_heartbeat=NOW() WHERE channel_id=$1 RETURNING session_key")
        .bind(channel.to_string()).fetch_one(&rig.pool).await.unwrap();
    let settlement = tempfile::tempdir().unwrap();
    let stored = StoredRuntime::at(settlement.path());
    let mut before = stored.restart(case.shared.clone()).await;
    Arc::get_mut(&mut before)
        .unwrap()
        .restart
        .current_generation = 1;
    record_reply(&before, &case, settlement.path(), &case.record, 0).await;
    let shared = stored.restart(before).await;
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    registry.register("claude".into(), shared).await;
    let (_, talk) = rig.listeners_on(None, "talk", Some(registry));
    sqlx::query("INSERT INTO sessions (session_key, provider, status, agent_id, channel_id, thread_channel_id, active_turn_nonce, last_heartbeat)
        VALUES ('newer-thread','claude','turn_active','asker',$1,$2,'thread-turn',NOW() + interval '1 second')")
        .bind(channel.to_string()).bind((channel+10).to_string()).execute(&rig.pool).await.unwrap();
    let wrong_stop = phone
        .post_json(
            &talk,
            "/api/agents/asker/turn/stop",
            &json!({"channel_id": (CHANNEL + 999).to_string()}),
        )
        .await;
    assert_eq!(wrong_stop.status, 409, "{}", wrong_stop.body);
    assert_eq!(wrong_stop.body["code"], "channel_mismatch");
    let empty_stop = phone
        .post_json(
            &talk,
            "/api/agents/asker/turn/stop",
            &json!({"channel_id": "   "}),
        )
        .await;
    assert_eq!(empty_stop.status, 400, "{}", empty_stop.body);
    let stopped = phone
        .post_json(
            &talk,
            "/api/agents/asker/turn/stop",
            &json!({"channel_id":channel.to_string()}),
        )
        .await;
    assert_eq!(stopped.status, 200, "{}", stopped.body);
    assert_eq!(stopped.body["session_key"], key);
    assert_eq!(stopped.body["status"], "stopping");
    assert_eq!(stopped.body["intent"], "recorded");
    assert_eq!(stopped.body["delivery"], "sent");
    assert_eq!(case.escapes(), 1);
}

#[test]
fn device_port_opens_talk_and_manage_stages_and_shares_decision_admission_pg() {
    use crate::services::provider::cancel_token_claude_interrupt::HOSTED_CANCEL_OVERRIDE;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(|| HOSTED_CANCEL_OVERRIDE.set(Some(true)))
        .build()
        .unwrap();
    let rig = runtime.block_on(Rig::with_env_lock());
    let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    install_asker_config();
    let dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    runtime.block_on(check_device_stages(&rig));
    let inject_actors: Vec<String> = runtime.block_on(async {
        sqlx::query_scalar(
            "SELECT actor FROM audit_logs
             WHERE action = 'inject' AND detail->>'channel_id' = $1
             ORDER BY id",
        )
        .bind(CHANNEL.to_string())
        .fetch_all(&rig.pool)
        .await
        .unwrap()
    });
    assert_eq!(inject_actors, ["api:phone", "api:phone"]);
    drop(dedupe);
    drop(live);
    runtime.block_on(rig.close());
}

async fn check_device_stages(rig: &Rig) {
    let (app, server) = rig.servers(false);
    rig.start_bot();
    let phone = Phone::new();
    phone.connect(rig, &app).await;
    let owner_cookie = rig.login(&server).await;

    for access in ["talk", "manage"] {
        let mut bad = crate::config::Config::default();
        bad.mobile = serde_json::from_value(json!({
            "public_origin": ORIGIN, "listen_port": 8792, "access": access
        }))
        .unwrap();
        assert!(crate::config::validate_config(&bad).is_err());

        let mobile: MobileConfig = serde_json::from_value(json!({
            "public_origin": ORIGIN,
            "link_required": true,
            "listen_port": 8792,
            "access": access,
        }))
        .unwrap();
        let device_api = Router::new().nest("/api", rig.api_with(Some(OWNER), mobile));
        let info = phone.ask(&device_api, "GET", DEVICE).await;
        assert_eq!(info.status, 200, "{}", info.body);
        assert_eq!(info.body["features"]["access"], access);
    }

    let decision_a = rig.ask_with(json!({"ref": "phone-a"})).await;
    let owner_dm = rig
        .ask_with(json!({"ref": "phone-dm-owner", "recipient": {"dm_only": OWNER.to_string()}}))
        .await;
    let stranger_dm = rig
        .ask_with(
            json!({"ref": "phone-dm-stranger", "recipient": {"dm_only": STRANGER.to_string()}}),
        )
        .await;
    rig.sweep().await;

    let (_, read_port) = rig.listeners_on(None, "read", Some(rig.registry.clone()));
    let (_, talk_port) = rig.listeners_on(None, "talk", Some(rig.registry.clone()));
    let (usual_port, manage_port) = rig.listeners_on(
        Some("dashboard-fixture"),
        "manage",
        Some(rig.registry.clone()),
    );

    let queued_path = format!("/api/channels/{CHANNEL}/queued-inputs");
    let cancel_path = format!("/api/channels/{CHANNEL}/queued-inputs/cancel");
    let clear_path = format!("/api/channels/{CHANNEL}/clear");
    let settings_path = format!("/api/channels/{CHANNEL}/settings");
    let detail_a = format!("/api/decision-inbox/{decision_a}");
    let select_a = format!("/api/decision-inbox/{decision_a}/selection");
    let opine_a = format!("/api/decision-inbox/{decision_a}/opinions");
    let select_owner_dm = format!("/api/decision-inbox/{owner_dm}/selection");
    let detail_stranger = format!("/api/decision-inbox/{stranger_dm}");
    let select_stranger = format!("/api/decision-inbox/{stranger_dm}/selection");

    let talk_routes = [
        ("POST", "/api/agents/asker/turn/deliver"),
        ("POST", "/api/agents/asker/turn/stop"),
        ("POST", clear_path.as_str()),
        ("GET", queued_path.as_str()),
        ("POST", cancel_path.as_str()),
    ];
    let manage_routes = [
        ("GET", settings_path.as_str()),
        ("POST", settings_path.as_str()),
        ("GET", "/api/decision-inbox"),
        ("GET", detail_a.as_str()),
        ("POST", select_a.as_str()),
        ("POST", opine_a.as_str()),
        ("GET", "/api/automations"),
        ("POST", "/api/automations/control"),
    ];

    for (method, path) in talk_routes.into_iter().chain(manage_routes) {
        assert_eq!(
            refused(&phone.ask(&read_port, method, path).await),
            (403, "device_route_not_allowed"),
            "read {method} {path}"
        );
    }
    for (method, path) in manage_routes {
        assert_eq!(
            refused(&phone.ask(&talk_port, method, path).await),
            (403, "device_route_not_allowed"),
            "talk {method} {path}"
        );
    }

    for port in [&talk_port, &manage_port] {
        assert_eq!(
            refused(&phone.ask(port, "GET", "/api/settings").await),
            (403, "device_route_not_allowed")
        );
    }
    stop_older_channel(rig, &phone).await;
    talk_actions(rig, &phone, &talk_port).await;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let hosts = crate::config::session_hosts::force_for_test(Some(&local), &[(CHANNEL, &local)])
        .with_screen();
    let settings = phone.ask(&manage_port, "GET", &settings_path).await;
    assert_eq!(settings.status, 200, "{}", settings.body);
    assert_eq!(settings.body["provider"], "claude");
    let set_effort = phone
        .post_json(&manage_port, &settings_path, &json!({"effort": "high"}))
        .await;
    assert_eq!(set_effort.status, 200, "{}", set_effort.body);
    let updated = phone.ask(&manage_port, "GET", &settings_path).await;
    assert_eq!(updated.body["effort"], "high", "{}", updated.body);
    let available = &settings.body["available_models"];
    let current = &settings.body["model"];
    let model = available
        .as_array()
        .expect("Claude settings should list selectable models")
        .iter()
        .filter_map(Value::as_str)
        .find(|m| current != *m)
        .unwrap_or_else(|| panic!("no alternative to {current} in {available}"));
    let set_model = phone
        .post_json(&manage_port, &settings_path, &json!({"model":model}))
        .await;
    assert_eq!(set_model.status, 200, "{}", set_model.body);
    let saved = phone.ask(&manage_port, "GET", &settings_path).await;
    assert_eq!(saved.status, 200, "{}", saved.body);
    assert_eq!(saved.body["model"], model, "{}", saved.body);
    drop(hosts);

    rig.sql(
        "INSERT INTO routines (id,agent_id,name,script_ref,status,next_due_at)
        VALUES ('phone-task','asker','phone task','run.js','enabled','2035-01-01'),
               ('other-task','asker','other task','run.js','enabled','2035-01-01')",
    )
    .await;
    let active = async || {
        let list = phone.ask(&manage_port, "GET", "/api/automations").await;
        assert_eq!(list.status, 200, "{}", list.body);
        list.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["allowed_actions"] == json!(["stop"]))
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let id = "routine:phone-task".to_owned();
    assert!(active().await.contains(&id));
    let stopped = phone
        .post_json(
            &manage_port,
            "/api/automations/control",
            &json!({"action":"stop","scope":"item","id":id}),
        )
        .await;
    assert_eq!(stopped.status, 200, "{}", stopped.body);
    assert_eq!(stopped.body["summary"]["stopped"], 1, "{}", stopped.body);
    let remaining = active().await;
    assert!(!remaining.contains(&id));
    assert!(remaining.iter().any(|item| item == "routine:other-task"));
    for forbidden_setting in [
        json!({"allowall": true}),
        json!({"trust": true}),
        json!({"folder_trust": true}),
        json!({"bypass": true}),
    ] {
        let bad = phone
            .post_json(&manage_port, &settings_path, &forbidden_setting)
            .await;
        assert_eq!(bad.status, 400, "{forbidden_setting}: {}", bad.body);
    }

    let inbox = phone.ask(&manage_port, "GET", "/api/decision-inbox").await;
    assert_eq!(inbox.status, 200, "{}", inbox.body);
    assert_eq!(inbox.headers["cache-control"], "private, no-store");
    assert!(inbox.cookies().is_empty());
    let listed_ids: Vec<&str> = inbox.body["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["request_id"].as_str())
        .collect();
    assert!(listed_ids.contains(&decision_a.to_string().as_str()));
    assert!(listed_ids.contains(&owner_dm.to_string().as_str()));
    assert!(!listed_ids.contains(&stranger_dm.to_string().as_str()));

    let detail = phone.ask(&manage_port, "GET", &detail_a).await;
    assert_eq!(detail.status, 200, "{}", detail.body);
    assert!(detail.cookies().is_empty());
    assert_eq!(
        refused(&phone.ask(&manage_port, "GET", &detail_stranger).await),
        (404, "decision_not_found")
    );
    assert_eq!(
        refused(
            &phone
                .post_json(
                    &manage_port,
                    &select_stranger,
                    &json!({"option_ordinal": 1})
                )
                .await
        ),
        (404, "decision_not_found")
    );
    let card_token_select = format!("/api/decision-inbox/{}/selection", Uuid::new_v4().simple());
    assert_eq!(
        refused(
            &phone
                .post_json(
                    &manage_port,
                    &card_token_select,
                    &json!({"option_ordinal": 1})
                )
                .await
        ),
        (404, "decision_not_found")
    );

    let opinion_body = json!({"text": "폰 의견", "idempotency_key": Uuid::new_v4()});
    let opined = phone.post_json(&manage_port, &opine_a, &opinion_body).await;
    assert_eq!(opined.status, 201, "{}", opined.body);
    assert_eq!(opined.body["recorded"], true);
    assert!(opined.cookies().is_empty());
    let repeated_opinion = phone.post_json(&manage_port, &opine_a, &opinion_body).await;
    assert_eq!(repeated_opinion.status, 200, "{}", repeated_opinion.body);
    assert_eq!(repeated_opinion.body["recorded"], false);

    let open_a = rig.read(decision_a).await;
    let pressed = click(&open_a, OWNER, &open_a.button_handles[0], 800);
    rig.gateway(serenity::FullEvent::InteractionCreate {
        interaction: serenity::Interaction::Component(pressed),
    })
    .await;
    assert_eq!(rig.read(decision_a).await.selected_option, Some(1));

    let conflict_select = phone
        .post_json(&manage_port, &select_a, &json!({"option_ordinal": 2}))
        .await;
    assert_eq!(refused(&conflict_select), (409, "already_selected"));
    let same_select = phone
        .post_json(&manage_port, &select_a, &json!({"option_ordinal": 1}))
        .await;
    assert_eq!(same_select.status, 200, "{}", same_select.body);
    assert_eq!(same_select.body["recorded"], false);

    let phone_first = phone
        .post_json(
            &manage_port,
            &select_owner_dm,
            &json!({"option_ordinal": 2}),
        )
        .await;
    assert_eq!(phone_first.status, 201, "{}", phone_first.body);
    assert_eq!(phone_first.body["recorded"], true);
    assert!(phone_first.cookies().is_empty());
    assert_eq!(rig.read(owner_dm).await.selected_option, Some(2));
    let phone_second = phone
        .post_json(
            &manage_port,
            &select_owner_dm,
            &json!({"option_ordinal": 1}),
        )
        .await;
    assert_eq!(refused(&phone_second), (409, "already_selected"));

    let browser_headers = [
        ("authorization", "Bearer dashboard-fixture"),
        ("content-type", "application/json"),
        ("cookie", owner_cookie.as_str()),
        ("host", "localhost"),
    ];
    let browser_no_origin = signed(
        &usual_port,
        ("POST", &select_owner_dm),
        "",
        &json!({"option_ordinal": 2}).to_string(),
        &browser_headers,
    )
    .await;
    assert_eq!(refused(&browser_no_origin), (403, "origin_mismatch"));
    let api_no_origin = signed(
        &server,
        ("POST", select_owner_dm.strip_prefix("/api").unwrap()),
        "",
        &json!({"option_ordinal": 2}).to_string(),
        &browser_headers,
    )
    .await;
    assert_eq!(refused(&api_no_origin), (403, "origin_mismatch"));

    let revoked = phone.ask(&app, "DELETE", DEVICE).await;
    assert_eq!(revoked.status, 200, "{}", revoked.body);
    assert_eq!(revoked.body["revoked"], true);
    for (method, path) in talk_routes.into_iter().chain(manage_routes) {
        assert_eq!(
            refused(&phone.ask(&manage_port, method, path).await),
            (401, "device_revoked"),
            "revoked {method} {path}"
        );
    }
}
