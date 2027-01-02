use super::*;
use crate::db::postgres::shared_config::insert_choice;
use crate::services::chat::button_cards::fixtures::{
    choose, discord_press, permission_prompt, queued_after_refusal,
};

const CARDS: &str = "/api/mobile/v2/cards";
const PERSON: &str = "9";

impl Phone {
    async fn send(&self, app: &Router, path: &str, body: &Value) -> Reply {
        let (path, body) = (format!("{CARDS}/{path}"), body.to_string());
        let proof = self.key.proof("POST", &path, &body);
        signed(app, ("POST", &path), &proof, &body, &[]).await
    }

    async fn sync(&self, app: &Router, known: &Value) -> Value {
        let synced = self.send(app, "sync", &json!({"known": known})).await;
        assert_eq!(synced.status, 200, "{}", synced.body);
        synced.body
    }

    async fn press(&self, app: &Router, card: &str, (revision, part): (i64, &str)) -> Reply {
        let body = json!({"channel_id": "42", "revision": revision, "component_id": part, "kind": "button"});
        self.send(app, &format!("{card}/press"), &body).await
    }
}

impl Rig {
    fn cards_server(&self, cards: bool) -> Router {
        self.cards_server_on(cards, None)
    }

    fn cards_server_on(&self, cards: bool, registry: Option<Arc<HealthRegistry>>) -> Router {
        let mobile = json!({"public_origin": ORIGIN, "link_required": true, "cards": cards});
        let mobile = serde_json::from_value(mobile).unwrap();
        let server = self.api_on(Some(OWNER), mobile, registry);
        Router::new().nest("/api", server)
    }

    async fn asked(&self, message: u64, tool_question: bool, choices: Value) -> (String, String) {
        let prompt =
            json!({"title": "Claude 질문", "text": "어느 색이 좋아요?", "choices": choices});
        self.stored(
            message,
            json!({"tool_question": tool_question, "prompt": prompt}),
        )
        .await
    }

    async fn stored(&self, message: u64, fields: Value) -> (String, String) {
        let (nonce, opened) = (Uuid::new_v4().simple().to_string(), Uuid::new_v4());
        let mut card = json!({"boot": opened, "provider": "claude", "bot": self.shared.token_hash,
            "nonce": nonce, "opened": opened, "guild": GUILD, "channel": CHILD, "message": message,
            "state": "open", "revision": 1, "shown": 1,
            "home": {"parent": CHANNEL, "agent": "relay", "created_at": chrono::Utc::now()}});
        let fields = fields.as_object().unwrap().clone();
        card.as_object_mut().unwrap().extend(fields);
        insert_choice(&self.pool, &nonce, &card.to_string())
            .await
            .unwrap();
        (
            format!("{nonce}-{message}"),
            format!("sc:{nonce}:{opened}:1:1"),
        )
    }

    async fn card(
        &self,
        message: i64,
        kind: Option<&str>,
        question: Option<&str>,
        card: Value,
    ) -> String {
        let token = Uuid::new_v4().simple().to_string();
        sqlx::query(
            "INSERT INTO discord_chat_cards(card_token,channel_id,parent_channel_id,agent_id,provider,
                card_message_id,snapshot,expires_at,kind,question)
             VALUES($1,42,41,'relay','claude',$2,$3,'9999-01-01',$4,$5)",
        )
        .bind(&token)
        .bind(message)
        .bind(card)
        .bind(kind)
        .bind(question)
        .execute(&self.pool)
        .await
        .unwrap();
        token
    }

    async fn pending(&self, card: &str) -> (i64, String, Value) {
        sqlx::query_as(
            "SELECT revision,delivery_state,COALESCE(pending_payload,'null') FROM discord_chat_cards WHERE card_token=$1",
        )
        .bind(card)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }
}

fn button(id: &str) -> [Value; 2] {
    let label = format!("{id}-label");
    [
        json!({"id": id, "component": "Button", "child": label, "action": {"event": {"name": id}}}),
        json!({"id": label, "component": "Text", "text": id}),
    ]
}

fn surface(mut parts: Vec<Value>) -> Value {
    let children: Vec<_> = parts
        .iter()
        .filter(|part| !part["id"].as_str().unwrap().ends_with("-label"))
        .map(|part| part["id"].clone())
        .collect();
    parts.push(json!({"id": "root", "component": "Card", "children": children}));
    json!({"version": "1.0", "createSurface": {
        "surfaceId": "ask", "catalogId": "https://openui.com/catalogs/channels", "oneShot": true,
        "dataModel": {"chosen": []}, "components": parts,
    }})
}

fn oversized_text() -> Value {
    let options: Vec<_> = (0..30)
        .map(|i| json!({"label": format!("선택 {i}"), "value": format!("v{i}")}))
        .collect();
    let mut parts = vec![
        json!({"id": "body", "component": "Text", "text": "가".repeat(4001)}),
        json!({"id": "pick", "component": "Select", "submitOnSelect": false, "options": options, "value": {"@path": "/chosen"}}),
    ];
    parts.extend(button("send"));
    parts.extend(button("stop"));
    surface(parts)
}

fn oversized_components() -> Value {
    let mut parts: Vec<_> = (0..36)
        .map(|i| json!({"id":format!("line{i}"),"component":"Divider"}))
        .collect();
    parts.extend(button("send"));
    parts.extend(button("stop"));
    surface(parts)
}

fn six_fields() -> Value {
    let fields: Vec<_> = (0..6)
        .map(|i| json!({"id":format!("field{i}"),"label":format!("Value {i}")}))
        .collect();
    surface(vec![
        json!({"id":"form","component":"Modal","title":"Values","label":"Send","fields":fields}),
    ])
}

fn ids(listed: &Value) -> Vec<&str> {
    let order = listed["order"].as_array().unwrap();
    order.iter().map(|id| id.as_str().unwrap()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mobile_card_list_is_not_filled_by_channels_without_an_agent_pg() {
    let rig = Rig::new().await;
    let open = rig.cards_server(true);
    rig.start_bot();
    let phone = Phone::new();
    phone.connect(&rig, &open).await;
    let mut config = crate::config::Config::default();
    config.agents = serde_yaml::from_str(
        "[{id: relay, name: Relay, provider: claude, channels: {claude: '41'}}]",
    )
    .unwrap();
    crate::config_live_reload::install(config);
    let kept = rig
        .card(1, Some("card"), None, surface(button("yes").to_vec()))
        .await;
    rig.sql(
        "INSERT INTO discord_chat_cards(card_token,channel_id,agent_id,provider,card_message_id,
            snapshot,expires_at,kind,created_at)
         SELECT 'gone'||n,77,'gone','claude',1000+n,'{}','9999-01-01','card',now()+interval '1 minute'
         FROM generate_series(1,100) n",
    )
    .await;
    let listed = phone.sync(&open, &json!({})).await;
    assert_eq!(ids(&listed), [&kept]);
    assert!(listed["next_after"].is_null());
    rig.sql(
        "INSERT INTO discord_chat_cards(card_token,channel_id,parent_channel_id,agent_id,provider,
            card_message_id,snapshot,expires_at,kind,created_at)
         SELECT 'page'||LPAD(n::text,3,'0'),42,41,'relay','claude',2000+n,'{}','9999-01-01','card',
            (SELECT created_at FROM discord_chat_cards WHERE card_message_id=1)-interval '1 second'
         FROM generate_series(1,105) n",
    )
    .await;
    rig.sql(
        "UPDATE discord_chat_cards SET after_turn_id='discord:42:123' WHERE card_token='page001'",
    )
    .await;
    let mut known = serde_json::Map::new();
    let mut delivered = Vec::new();
    let first_order: Vec<_> = std::iter::once(kept.clone())
        .chain((1..=99).map(|n| format!("page{n:03}")))
        .collect();
    let mut after = None;
    for _ in 0..5 {
        let page = phone.sync(&open, &json!(known)).await;
        assert_eq!(
            ids(&page),
            first_order.iter().map(String::as_str).collect::<Vec<_>>()
        );
        for item in page["cards"].as_array().unwrap() {
            let id = item["card_id"].as_str().unwrap();
            assert!(known.insert(id.to_owned(), item["mark"].clone()).is_none());
            let expected = (id == "page001").then_some("discord:42:123");
            assert_eq!(item["after_turn_id"], json!(expected));
            delivered.push(id.to_owned());
        }
        if page["more"] == false {
            after = Some(page["next_after"].as_str().unwrap().to_owned());
            break;
        }
        assert!(page["next_after"].is_null());
        assert!(delivered.len() < 100);
    }
    let after = after.expect("cursor after all 100 cards have been delivered");
    assert_eq!(delivered, first_order);
    rig.sql(
        "INSERT INTO discord_chat_cards(card_token,channel_id,parent_channel_id,agent_id,provider,
            card_message_id,snapshot,expires_at,kind,created_at)
         SELECT 'page000',42,41,'relay','claude',3001,'{}'::jsonb,'9999-01-01'::timestamptz,'card',created_at
           FROM discord_chat_cards WHERE card_token='page001'
         UNION ALL
         SELECT 'newest',42,41,'relay','claude',3002,'{}','9999-01-01','card',now()+interval '2 minutes'
         UNION ALL
         SELECT 'page103a',42,41,'relay','claude',3003,'{}','9999-01-01','card',created_at
           FROM discord_chat_cards WHERE card_token='page001'
         UNION ALL
         SELECT 'page103b',42,77,'relay','claude',3004,'{}','9999-01-01','card',created_at
           FROM discord_chat_cards WHERE card_token='page001'
         UNION ALL
         SELECT 'page103c',42,41,'relay','claude',3005,'{}','9999-01-01',NULL,created_at
           FROM discord_chat_cards WHERE card_token='page001'",
    ).await;
    let later = phone
        .send(&open, "sync", &json!({"known": known,"after":after}))
        .await;
    assert_eq!(later.status, 200, "{}", later.body);
    let expected = [
        "page100", "page101", "page102", "page103", "page103a", "page104", "page105",
    ];
    assert_eq!(ids(&later.body), expected);
    assert!(later.body["next_after"].is_null());
    assert_eq!(later.body["cards"].as_array().unwrap().len(), 7);
    let invalid = phone
        .send(&open, "sync", &json!({"after": "invalid"}))
        .await;
    assert_eq!(refused(&invalid), (400, "invalid_cursor"));
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mobile_card_answer_is_taken_once_and_only_while_cards_are_open_pg() {
    let rig = Rig::new().await;
    let (closed, open) = (rig.cards_server(false), rig.cards_server(true));
    rig.start_bot();
    let phone = Phone::new();
    let refusal = phone.press(&closed, "any", (0, "send")).await;
    assert_eq!(refused(&refusal), (503, "cards_not_open"));
    assert_eq!(
        refused(&phone.press(&open, "any", (0, "send")).await),
        (401, "device_unknown")
    );
    phone.connect(&rig, &closed).await;

    let mut config = crate::config::Config::default();
    config.agents = serde_yaml::from_str(
        "[{id: relay, name: Relay, provider: claude, channels: {claude: '41'}}]",
    )
    .unwrap();
    crate::config_live_reload::install(config);
    let yes = || surface([button("yes"), button("no")].concat());
    let first = rig
        .card(1, Some("answer"), Some("먼저 할까요?"), yes())
        .await;
    let second = rig
        .card(2, Some("answer"), Some("나중에 할까요?"), yes())
        .await;
    let text_card = oversized_text();
    let component_card = oversized_components();
    assert_eq!(
        component_card["createSurface"]["components"]
            .as_array()
            .unwrap()
            .len(),
        41
    );
    for card in [&text_card, &component_card, &six_fields()] {
        let parsed = crate::services::chat::a2ui::Surface::posted(card).unwrap();
        assert!(
            crate::services::chat::discord_a2ui::card(
                &parsed,
                "example",
                0,
                crate::services::chat::a2ui::Phase::Live
            )
            .is_err()
        );
    }
    let large = rig.card(3, Some("card"), None, text_card.clone()).await;
    let hidden = rig.card(4, None, None, yes()).await;

    let listed = phone.sync(&open, &json!({})).await;
    assert_eq!(ids(&listed), [&large, &second, &first]);
    let cards = listed["cards"].as_array().unwrap();
    assert_eq!(cards[1]["question"], "나중에 할까요?");
    assert_eq!(cards[2]["question"], "먼저 할까요?");
    assert_eq!(cards[0]["surface"], text_card);
    let known: serde_json::Map<_, _> = cards
        .iter()
        .map(|card| {
            (
                card["card_id"].as_str().unwrap().to_owned(),
                card["mark"].clone(),
            )
        })
        .collect();
    let unchanged = phone.sync(&open, &Value::Object(known)).await;
    assert_eq!(unchanged["cards"], json!([]));
    assert_eq!(ids(&unchanged).len(), 3);

    let expires_at = async || {
        let read = sqlx::query_scalar("SELECT expires_at FROM mobile_devices");
        let expires_at: chrono::DateTime<chrono::Utc> = read.fetch_one(&rig.pool).await.unwrap();
        expires_at
    };
    rig.sql(
        "UPDATE mobile_devices SET renewed_at = NOW() - INTERVAL '25 hours',
             expires_at = NOW() + INTERVAL '10 days'",
    )
    .await;
    let due = expires_at().await;
    for (server, card, expected, renews) in [
        (&closed, &large, (503, "cards_not_open"), false),
        (&open, &hidden, (404, "card_not_found"), true),
    ] {
        let reply = phone.press(server, card, (0, "yes")).await;
        assert_eq!(refused(&reply), expected);
        assert_eq!(rig.pending(card).await, (0, "idle".into(), Value::Null));
        assert_eq!(expires_at().await > due, renews, "{expected:?}");
    }

    let choice = json!({"channel_id": "42", "revision": 0, "component_id": "pick", "kind": "choice", "values": ["v29"]});
    let chosen = phone.send(&open, &format!("{large}/press"), &choice).await;
    assert_eq!(chosen.status, 200, "{}", chosen.body);
    assert_eq!(
        (
            &chosen.body["card"]["state"],
            &chosen.body["card"]["revision"]
        ),
        (&json!("open"), &json!(1))
    );
    let sent = phone.press(&open, &large, (1, "send")).await;
    assert_eq!(sent.body["card"]["state"], "sending", "{}", sent.body);
    let again = phone.press(&open, &large, (1, "send")).await;
    assert_eq!((again.status, &again.body), (StatusCode::OK, &sent.body));
    let other = phone.press(&open, &large, (1, "stop")).await;
    assert_eq!(refused(&other), (409, "card_changed"));
    let (revision, state, payload) = rig.pending(&large).await;
    assert_eq!((revision, state.as_str()), (2, "pending"));
    assert!(payload["text"].as_str().unwrap().contains("v29"));

    let parts = rig
        .card(5, Some("card"), None, component_card.clone())
        .await;
    let modal = rig.card(6, Some("card"), None, six_fields()).await;
    let listed = phone.sync(&open, &json!({})).await;
    let cards = listed["cards"].as_array().unwrap();
    assert_eq!(
        cards.iter().find(|c| c["card_id"] == parts).unwrap()["surface"],
        component_card
    );
    assert_eq!(
        cards.iter().find(|c| c["card_id"] == modal).unwrap()["surface"],
        six_fields()
    );
    assert_eq!(phone.press(&open, &parts, (0, "send")).await.status, 200);
    assert_eq!(rig.pending(&parts).await.0, 1);

    let values: serde_json::Map<String, Value> = (0..6)
        .map(|i| {
            (
                format!("field{i}"),
                json!(if i == 0 {
                    "\u{0001}".repeat(4000)
                } else {
                    "가".repeat(2000)
                }),
            )
        })
        .collect();
    let form =
        json!({"channel_id":"42","revision":0,"component_id":"form","kind":"form","values":values});
    assert!(form.to_string().len() > 16 * 1024);
    let mut invalid = form.clone();
    invalid["values"]["field0"] = json!("x".repeat(4001));
    assert_eq!(
        refused(&phone.send(&open, &format!("{modal}/press"), &invalid).await),
        (400, "invalid_request")
    );
    invalid["values"]["field0"] = json!("x".repeat(3 * 1024 * 1024 + 4096));
    assert_eq!(
        refused(&phone.send(&open, &format!("{modal}/press"), &invalid).await),
        (400, "invalid_request")
    );
    assert_eq!(rig.pending(&modal).await, (0, "idle".into(), Value::Null));
    let response = phone.send(&open, &format!("{modal}/press"), &form).await;
    assert_eq!(response.status, 200, "{}", response.body);
    let (rev, state, payload) = rig.pending(&modal).await;
    assert_eq!((rev, state.as_str()), (1, "pending"));
    assert_eq!(
        serde_json::from_str::<Value>(payload["text"].as_str().unwrap()).unwrap(),
        form["values"]
    );
    assert_eq!(
        phone
            .send(&open, &format!("{modal}/press"), &form)
            .await
            .status,
        200
    );
    assert_eq!(rig.pending(&modal).await.0, 1);
    let denied_other = phone
        .send(
            &open,
            "sync",
            &json!({"known":{"irrelevant":"x".repeat(16 * 1024)}}),
        )
        .await;
    assert_eq!(refused(&denied_other), (400, "invalid_request"));
    assert_eq!(
        phone
            .send(&closed, &format!("{modal}/press"), &form)
            .await
            .status,
        503
    );
    let disabled_list = phone.sync(&closed, &json!({})).await;
    assert!(
        disabled_list["cards"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["card_id"] == modal && c["state"] == "sending")
    );
    assert_eq!(rig.pending(&modal).await.0, 1);

    let (app, discord) = tokio::join!(
        phone.press(&open, &second, (0, "yes")),
        discord_press(&rig.pool, "claude", (42, 2, PERSON), (&second, 0, 1))
    );
    assert_ne!(app.status == 200, discord, "{}", app.body);
    let (revision, _, payload) = rig.pending(&second).await;
    assert_eq!(revision, 1);
    let winner = if discord { "no" } else { "yes" };
    assert!(payload["text"].as_str().unwrap().contains(winner));

    rig.sql("UPDATE discord_chat_cards SET answerable_until=now() WHERE card_message_id=1")
        .await;
    let late = phone.press(&open, &first, (0, "yes")).await;
    assert_eq!(refused(&late), (409, "card_expired"));

    assert_eq!(phone.ask(&open, "DELETE", DEVICE).await.status, 200);
    let after = [
        phone.send(&open, "sync", &json!({"known": {}})).await,
        phone.press(&open, &second, (1, "no")).await,
        phone
            .ask(&open, "GET", &format!("{CARDS}/{large}/assets/0"))
            .await,
    ];
    for reply in &after {
        assert_eq!(refused(reply), (401, "device_revoked"));
    }
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mobile_lists_a_tool_question_and_takes_one_answer_across_app_and_discord_pg() {
    let rig = Rig::new().await;
    let open = rig.cards_server_on(true, Some(rig.registry.clone()));
    rig.start_bot();
    let phone = Phone::new();
    phone.connect(&rig, &open).await;
    let mut config = crate::config::Config::default();
    let agent = json!({"id": "relay", "name": "Relay", "provider": "claude",
        "channels": {"claude": {"id": CHANNEL.to_string()}}});
    config.agents = vec![serde_json::from_value(agent).unwrap()];
    crate::config_live_reload::install(config);
    let colors = || json!([{"option": [1, "파랑"]}, {"option": [2, "초록"]}, "write"]);
    let (raced, discord_id) = rig.asked(21, true, colors()).await;
    let (written, _) = rig.asked(22, true, colors()).await;
    let (permission, _) = rig.asked(23, false, json!(["allow_once", "deny"])).await;
    let (numbered, _) = rig.asked(24, false, colors()).await;
    let press = async |card: &str, channel: u64, revision: i64, input: Value| {
        let mut body = json!({"channel_id": channel.to_string(), "revision": revision});
        body.as_object_mut()
            .unwrap()
            .extend(input.as_object().unwrap().clone());
        phone.send(&open, &format!("{card}/press"), &body).await
    };
    let first = || json!({"component_id": "0", "kind": "button"});

    let listed = phone.sync(&open, &json!({})).await;
    assert_eq!(ids(&listed), [&written, &raced]);
    for hidden in [&permission, &numbered] {
        let reply = press(hidden, CHILD, 1, first()).await;
        assert_eq!(refused(&reply), (404, "card_not_found"));
    }
    let elsewhere = press(&raced, CHANNEL, 1, first()).await;
    assert_eq!(refused(&elsewhere), (404, "card_not_found"));
    let stale = press(&raced, CHILD, 0, first()).await;
    assert_eq!(refused(&stale), (409, "card_changed"));

    let (app, discord) = tokio::join!(
        press(&raced, CHILD, 1, first()),
        choose(&rig.shared, &discord_id, (GUILD, CHILD, 21, OWNER))
    );
    assert_ne!(app.status == 200, discord, "{}", app.body);
    let (by, answer) = match discord {
        true => ("discord", "초록"),
        false => ("app", "파랑"),
    };
    let text = json!({"component_id": "w2", "kind": "form", "values": {"answer": "보라"}});
    let sent = press(&written, CHILD, 1, text.clone()).await;
    assert_eq!(sent.status, 200, "{}", sent.body);
    let again = press(&written, CHILD, 1, text).await;
    assert_eq!((again.status, &again.body), (StatusCode::OK, &sent.body));
    let listed = phone.sync(&open, &json!({})).await;
    let cards = listed["cards"].as_array().unwrap();
    for (card, by, answer) in [(&cards[0], "app", "보라"), (&cards[1], by, answer)] {
        let taken = (&card["revision"], &card["answered_by"], &card["answer"]);
        assert_eq!(taken, (&json!(2), &json!(by), &json!(answer)));
        assert_eq!(card["state"], "sending");
    }
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mobile_answers_a_permission_request_once_and_never_a_folder_trust_pg() {
    let rig = Rig::new().await;
    let open = rig.cards_server_on(true, Some(rig.registry.clone()));
    rig.start_bot();
    let phone = Phone::new();
    phone.connect(&rig, &open).await;
    let mut config = crate::config::Config::default();
    let agent = json!({"id": "relay", "name": "Relay", "provider": "claude",
        "channels": {"claude": {"id": CHANNEL.to_string()}}});
    config.agents = vec![serde_json::from_value(agent).unwrap()];
    crate::config_live_reload::install(config);

    let command = format!("Claude Bash\ntouch {}", "가".repeat(3000));
    let prompt = permission_prompt(&command);
    let now = chrono::Utc::now();
    let asks = |fields: Value| {
        let deadline = now + chrono::TimeDelta::minutes(10);
        let mut card = json!({"tool_permission": true, "deadline": deadline, "prompt": prompt});
        card.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        card
    };
    let trust = |choices: Value, shown: bool| {
        json!({"tool_permission": shown,
            "prompt": {"title": "Claude 권한 요청", "text": "폴더 신뢰", "choices": choices}})
    };
    let (raced, discord_id) = rig.stored(31, asks(json!({}))).await;
    let (late, _) = rig.stored(32, asks(json!({"deadline": now}))).await;
    let over = json!({"state": "closed", "ended": "by_ai"});
    let (over, _) = rig.stored(33, asks(over)).await;
    let refused_late = json!({"state": "closed", "ended": "answered", "answered_by": "timeout"});
    let (refused_late, _) = rig.stored(34, asks(refused_late)).await;
    let hidden = [
        rig.stored(35, trust(json!(["trust", "deny"]), true))
            .await
            .0,
        rig.stored(36, trust(json!(["deny"]), false)).await.0,
    ];
    let press = async |card: &str| {
        let body = json!({"channel_id": CHILD.to_string(), "revision": 1,
            "component_id": "0", "kind": "button"});
        phone.send(&open, &format!("{card}/press"), &body).await
    };
    let find = |listed: &Value, id: &str| {
        let cards = listed["cards"].as_array().unwrap();
        cards
            .iter()
            .find(|card| card["card_id"] == id)
            .unwrap()
            .clone()
    };

    let listed = phone.sync(&open, &json!({})).await;
    assert_eq!(ids(&listed), [&refused_late, &over, &late, &raced]);
    let asked = find(&listed, &raced);
    assert_eq!(
        (&asked["asks"], &asked["state"]),
        (&json!("permission"), &json!("open"))
    );
    assert!(asked["ended_reason"].is_null() && asked["answerable_until"].is_string());
    let parts = asked["surface"]["createSurface"]["components"]
        .as_array()
        .unwrap();
    let body = parts.iter().find(|part| part["id"] == "text").unwrap();
    assert!(body["text"].as_str().unwrap().contains(&command));
    for (card, state, reason, refusal) in [
        (&late, "expired", "timed_out", "card_expired"),
        (&over, "withdrawn", "ended_by_ai", "card_closed"),
        (&refused_late, "answered", "timed_out", "card_closed"),
    ] {
        let shown = find(&listed, card);
        assert_eq!(
            (&shown["state"], &shown["ended_reason"]),
            (&json!(state), &json!(reason))
        );
        assert_eq!(refused(&press(card).await), (409, refusal));
    }
    for card in &hidden {
        assert_eq!(refused(&press(card).await), (404, "card_not_found"));
    }

    let (app, discord) = tokio::join!(
        press(&raced),
        choose(&rig.shared, &discord_id, (GUILD, CHILD, 31, OWNER))
    );
    assert_ne!(app.status == 200, discord, "{}", app.body);
    let (by, answer) = match discord {
        true => ("discord", "거절"),
        false => ("app", "이번 한 번 허용"),
    };
    let taken = find(&phone.sync(&open, &json!({})).await, &raced);
    assert_eq!(taken["state"], "sending");
    assert_eq!(
        (&taken["revision"], &taken["answered_by"], &taken["answer"]),
        (&json!(2), &json!(by), &json!(answer))
    );
    let person = json!({"state": "closed", "ended": "answered", "answered_by": "app"});
    let (person, _) = rig.stored(37, asks(person)).await;
    for (provider, card, resumed) in [
        (ProviderKind::Claude, &refused_late, 0),
        (ProviderKind::Antigravity, &person, 0),
        (ProviderKind::Antigravity, &refused_late, 1),
    ] {
        let queued = queued_after_refusal(&rig.pool, provider, card).await;
        assert_eq!(queued.len(), resumed, "{queued:?}");
    }
    rig.close().await;
}
