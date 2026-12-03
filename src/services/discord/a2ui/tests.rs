use super::{CATALOG, Control, Surface, SurfaceError};
use serde_json::{Value, json};

fn fixture_id(id: &str) -> String {
    format!("a2ui:{id}")
}

fn fixture_click(surface: &mut Surface, input: &Value) -> Result<Value, SurfaceError> {
    let mut controls = surface.render(fixture_id)?.controls;
    let id = super::text(&input["custom_id"])?;
    match controls.remove(id) {
        Some(Control::Button { action }) if input["component_type"] == 2 => Ok(action),
        Some(Control::ChoicePicker { path }) if input["component_type"] == 3 => {
            let values = input["values"]
                .as_array()
                .ok_or(SurfaceError("expected a selection array"))?;
            surface.select(&path, values)?;
            Ok(Value::Null)
        }
        _ => Err(SurfaceError("unknown control or mismatched component type")),
    }
}

#[test]
fn upstream_surface_wire_contract() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("cases.json")).unwrap();
    let mut count = 0;
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let mut surface =
            Surface::new(&case["create"]).unwrap_or_else(|err| panic!("{name}: {err}"));
        for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            let op = step[0].as_str().unwrap();
            let at = format!("{name}, step {} ({op})", index + 1);
            match op {
                "message" => {
                    let rendered = surface
                        .render(fixture_id)
                        .unwrap_or_else(|err| panic!("{at}: {err}"));
                    assert_eq!(
                        serde_json::to_value(rendered.message).unwrap(),
                        step[1],
                        "{at}"
                    );
                }
                "model" => assert_eq!(surface.model(), &step[1], "{at}"),
                "restore" => {
                    let saved = serde_json::to_string(&surface.snapshot()).unwrap();
                    surface = Surface::new(&serde_json::from_str(&saved).unwrap())
                        .unwrap_or_else(|err| panic!("{at}: {err}"));
                }
                "apply" => surface
                    .apply(&step[1])
                    .unwrap_or_else(|err| panic!("{at}: {err}")),
                "click" => assert_eq!(
                    fixture_click(&mut surface, &step[1])
                        .unwrap_or_else(|err| panic!("{at}: {err}")),
                    step[2],
                    "{at}"
                ),
                "rejectClick" | "rejectUpdate" => {
                    let before = surface.snapshot();
                    if op == "rejectClick" {
                        assert!(fixture_click(&mut surface, &step[1]).is_err(), "{at}");
                    } else {
                        assert!(surface.apply(&step[1]).is_err(), "{at}");
                    }
                    assert_eq!(surface.snapshot(), before, "{at}");
                }
                _ => panic!("{at}: unknown fixture operation"),
            }
            count += 1;
        }
    }
    assert_eq!((cases.len(), count), (5, 49));
}

#[test]
fn discord_text_budget_counts_utf16_and_rejects_updates_atomically() {
    let text = "😀".repeat(1000);
    let mut surface = Surface::new(&json!({"version": "1.0", "createSurface": {
        "surfaceId": "unicode", "catalogId": CATALOG, "dataModel": {"tail": text},
        "components": [
            {"id": "root", "component": "Column", "children": ["first", "last"]},
            {"id": "first", "component": "Text", "text": text},
            {"id": "last", "component": "Text", "text": {"@path": "/tail"}},
        ],
    }}))
    .unwrap();
    let before = surface.snapshot();
    let message = serde_json::to_value(surface.render(fixture_id).unwrap().message).unwrap();
    assert_eq!(message["components"][0]["components"][1]["content"], text);
    let update = json!({"version": "1.0", "updateDataModel": {
        "surfaceId": "unicode", "path": "/tail", "value": format!("{text}x"),
    }});
    assert!(surface.apply(&update).is_err());
    assert_eq!(surface.snapshot(), before);
}

fn create_surface_envelope() -> Value {
    json!({"version": "1.0", "createSurface": {
        "surfaceId": "summary", "catalogId": CATALOG,
        "components": [{"id": "root", "component": "Text", "text": "요약"}],
    }})
}

#[test]
fn a2ui_fence_recognizes_only_one_top_level_create() {
    let envelope = create_surface_envelope();
    let json = serde_json::to_string_pretty(&envelope).unwrap();
    let fence = format!("```a2ui\n{json}\n```");
    let body = format!("결과\n{fence}\n끝");
    let detected = super::detect_surface(&body).unwrap();
    assert_eq!(detected.surface.id(), "summary");
    assert_eq!(detected.original_json, format!("{json}\n"));
    assert_eq!(&body[detected.fence_range], fence);
    assert!(super::detect_surface(&fence.replace('\n', "\r\n")).is_some());

    let prefix_lines = |prefix: &str| {
        fence
            .lines()
            .map(|line| format!("{prefix}{line}\n"))
            .collect::<String>()
    };
    let duplicate_key = format!(
        "```a2ui\n{{\"version\":\"1.0\",\"createSurface\":null,\"createSurface\":{}}}\n```",
        envelope["createSurface"]
    );
    for (label, body) in [
        ("inline", format!("example {fence}")),
        ("indented fence", prefix_lines("  ")),
        ("indented code", prefix_lines("    ")),
        ("quote", prefix_lines("> ")),
        ("Discord multiline quote", format!(">>> example\n{fence}")),
        ("backtick outer fence", format!("````md\n{fence}\n````")),
        ("tilde outer fence", format!("~~~md\n{fence}\n~~~")),
        ("same-length outer fence", format!("```md\n{fence}")),
        ("wrong opener", fence.replacen("```a2ui", "``` a2ui", 1)),
        (
            "extra info",
            fence.replacen("```a2ui", "```a2ui example", 1),
        ),
        ("missing closer", format!("```a2ui\n{json}")),
        ("invalid JSON", "```a2ui\n{\n```".into()),
        ("wrong version", fence.replace("\"1.0\"", "\"0.9\"")),
        ("update", fence.replace("createSurface", "updateComponents")),
        ("array", format!("```a2ui\n[{json}]\n```")),
        ("second document", format!("```a2ui\n{json}\n{json}\n```")),
        ("second create key", duplicate_key),
        ("second fence", format!("{fence}\n{fence}")),
    ] {
        assert!(super::detect_surface(&body).is_none(), "{label}");
    }
}

#[tokio::test]
async fn a2ui_pg_claim_and_revision_cas_keep_one_winner() {
    use super::store::{CardKey, CardStatus, claim, compare_and_swap, load};
    use crate::db::dispatch_test_db::DispatchPostgresTestDb;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let db = DispatchPostgresTestDb::create("adk_a2ui", "A2UI card store").await;
    let pool = db.connect_and_migrate().await;
    let key = CardKey {
        channel_id: 42,
        source_message_key: "unit:reply",
        surface_id: "summary",
    };
    let envelope = create_surface_envelope();
    let original = serde_json::to_string_pretty(&envelope).unwrap();
    let compact = envelope.to_string();
    let snapshot = Surface::new(&envelope).unwrap().snapshot();
    let competing = await_within(
        async {
            tokio::try_join!(
                claim(&pool, &key, &snapshot, Some(&original)),
                claim(&pool, &key, &snapshot, Some(&compact))
            )
        },
        WAIT_CAP,
    )
    .await
    .unwrap();
    assert_ne!(competing.0, competing.1);

    let initial = load(&pool, &key).await.unwrap().unwrap();
    assert_eq!((initial.status, initial.revision), (CardStatus::Claimed, 0));
    let winning_json = if competing.0 { &original } else { &compact };
    assert_eq!(
        initial.original_json.as_deref(),
        Some(winning_json.as_str())
    );
    assert_eq!(initial.snapshot, snapshot);

    let mut edited = snapshot.clone();
    edited["createSurface"]["dataModel"] = json!({"selected": "first"});
    let (first, second) = await_within(
        async {
            tokio::try_join!(
                compare_and_swap(&pool, &key, 0, CardStatus::Posted, Some("123"), &edited),
                compare_and_swap(&pool, &key, 0, CardStatus::Posted, Some("456"), &snapshot),
            )
        },
        WAIT_CAP,
    )
    .await
    .unwrap();
    let (message_id, winning_snapshot) = match (first, second) {
        (Some(1), None) => ("123", edited),
        (None, Some(1)) => ("456", snapshot),
        outcome => panic!("expected one revision winner, got {outcome:?}"),
    };
    let posted = load(&pool, &key).await.unwrap().unwrap();
    assert_eq!((posted.status, posted.revision), (CardStatus::Posted, 1));
    assert_eq!(posted.card_message_id.as_deref(), Some(message_id));
    assert_eq!(posted.snapshot, winning_snapshot);
    assert_eq!(posted.original_json, initial.original_json);
    assert!(
        !claim(&pool, &key, &winning_snapshot, Some(&original))
            .await
            .unwrap()
    );
    pool.close().await;
    db.drop().await;
}
