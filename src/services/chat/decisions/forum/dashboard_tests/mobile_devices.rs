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
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in [("dpop", proof)].iter().chain(extra) {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::from(body.to_string())).unwrap();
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
