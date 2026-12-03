use super::{CATALOG, Control, Surface, SurfaceError};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

const CASES: &str = include_str!("../../../../tests/fixtures/a2ui/cases.json");
const ACTION_TIME: DateTime<Utc> = DateTime::UNIX_EPOCH;

fn fixture_id(id: &str) -> String {
    format!("a2ui:{id}")
}

fn fixture_click(surface: &mut Surface, input: &Value) -> Result<Value, SurfaceError> {
    let mut controls = surface.render(fixture_id)?.controls;
    let id = super::text(&input["custom_id"])?;
    match controls.remove(id) {
        Some(control @ Control::Button { .. }) if input["component_type"] == 2 => control
            .button_action_at(ACTION_TIME)
            .ok_or(SurfaceError("expected a button")),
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
    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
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
                "click" => {
                    let mut expected = step[2].clone();
                    if let Some(action) = expected.get_mut("action") {
                        action["timestamp"] = json!("1970-01-01T00:00:00+00:00");
                    }
                    assert_eq!(
                        fixture_click(&mut surface, &step[1]).unwrap(),
                        expected,
                        "{at}"
                    );
                }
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
fn a2ui_fence_recognizes_top_level_creates_in_order() {
    let envelope = create_surface_envelope();
    let json = serde_json::to_string_pretty(&envelope).unwrap();
    let fence = format!("```a2ui\n{json}\n```");
    let mut body = format!("결과\n{fence}\n끝");
    let detected = super::detect_surface(&body).unwrap();
    assert_eq!(detected.surface.id(), "summary");
    assert_eq!(detected.original_json, format!("{json}\n"));
    assert_eq!(&body[detected.fence_range.clone()], fence);
    let range = detected.fence_range;
    body.replace_range(range, "");
    assert_eq!(body, "결과\n\n끝");
    assert!(super::detect_surface(&fence.replace('\n', "\r\n")).is_some());
    let second_fence = fence.replace("summary", "details");
    assert!(
        super::detect_surface(&format!("{fence}\n{second_fence}")).is_some(),
        "two valid top-level A2UI fences must be accepted together"
    );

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
    ] {
        assert!(super::detect_surface(&body).is_none(), "{label}");
    }
}

#[tokio::test]
async fn a2ui_pg_capture_waits_for_body_and_keeps_one_winner() {
    use super::projection::{HiddenProjection, Projection, load_projection, record_keep};
    use super::store::{CapturedBlock, CardKey, CardStatus, capture_unit, compare_and_swap, load};
    use crate::db::dispatch_test_db::DispatchPostgresTestDb;
    use crate::services::tui_o::shadow::{
        ShadowProvider, UnitKey, UnitKind, unit_plan::digest_pieces,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use sqlx::types::Json;

    let db = DispatchPostgresTestDb::create("adk_a2ui", "A2UI card store").await;
    let pool = db.connect_and_migrate().await;
    let unit = UnitKey {
        channel_id: 42,
        provider: ShadowProvider::Claude,
        native_key: "reply".into(),
        kind: UnitKind::Body,
    };
    let key = CardKey {
        unit: &unit,
        block_index: 0,
    };
    let raw = create_surface_envelope().to_string();
    let fence = format!("```a2ui\n{raw}\n```");
    let snapshot = Surface::new(&create_surface_envelope()).unwrap().snapshot();
    let blocks = [CapturedBlock {
        snapshot: &snapshot,
        original_json: &raw,
        original_fence: &fence,
    }];
    let hide = || {
        let pieces = digest_pieces(vec![("body".into(), 4)]).unwrap();
        HiddenProjection::new(
            &format!("body\n{fence}"),
            std::iter::once(5..5 + fence.len()).collect(),
            1,
            pieces,
        )
        .unwrap()
    };
    let capture = || capture_unit(&pool, &unit, hide(), &blocks);
    let (first, second) = await_within(async { tokio::try_join!(capture(), capture()) }, WAIT_CAP)
        .await
        .unwrap();
    assert_ne!(first, second);
    assert!(!record_keep(&pool, &unit).await.unwrap());
    assert_eq!(
        load_projection(&pool, &unit).await.unwrap(),
        Some(Projection::HideV1(hide()))
    );

    let captured = load(&pool, &key).await.unwrap().unwrap();
    assert_eq!(
        captured.status,
        CardStatus::AwaitBody,
        "capture must await the last body piece"
    );
    assert_eq!(
        (
            captured.body_message_id,
            captured.card_message_id,
            captured.revision
        ),
        (None, None, 0)
    );
    assert_eq!(
        (captured.original_json, captured.original_fence),
        (raw, fence)
    );
    assert_eq!(
        compare_and_swap(&pool, &key, 0, &snapshot).await.unwrap(),
        None
    );

    // Seed the posted state consumed by the snapshot CAS.
    sqlx::query(
        "UPDATE discord_a2ui_cards SET status = 'posted', body_message_id = '1',
                 card_message_id = '2' WHERE unit_key = $1 AND block_index = 0",
    )
    .bind(Json(&unit))
    .execute(&pool)
    .await
    .unwrap();
    let mut edited = snapshot.clone();
    edited["createSurface"]["dataModel"] = json!({"selected": "first"});
    let (first, second) = await_within(
        async {
            tokio::try_join!(
                compare_and_swap(&pool, &key, 0, &edited),
                compare_and_swap(&pool, &key, 0, &snapshot)
            )
        },
        WAIT_CAP,
    )
    .await
    .unwrap();
    let winner = match (first, second) {
        (Some(1), None) => edited,
        (None, Some(1)) => snapshot,
        outcome => panic!("expected one revision winner, got {outcome:?}"),
    };
    let posted = load(&pool, &key).await.unwrap().unwrap();
    assert_eq!(
        (posted.status, posted.revision, posted.snapshot),
        (CardStatus::Posted, 1, winner)
    );
    pool.close().await;
    db.drop().await;
}

#[test]
fn discord_surface_limits_are_enforced_at_render_boundary() {
    let mut envelope = create_surface_envelope();
    let components = |count| {
        let ids: Vec<_> = (0..count).map(|index| format!("t{index}")).collect();
        let mut nodes = vec![json!({"id":"root","component":"Column","children":ids})];
        nodes.extend(
            ids.iter()
                .map(|id| json!({"id":id,"component":"Text","text":"x"})),
        );
        nodes
    };
    for (count, accepted) in [(39, true), (40, false)] {
        envelope["createSurface"]["components"] = json!(components(count));
        assert_eq!(
            Surface::new(&envelope).is_ok(),
            accepted,
            "{count} text nodes"
        );
    }

    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
    let mut picker_card = cases[0]["create"].clone();
    let picker = "/createSurface/components/2/options";
    for count in [0, 1, 25, 26] {
        let options: Vec<_> = (0..count)
            .map(|index| json!({"label":"option","value":format!("option-{index}")}))
            .collect();
        *picker_card.pointer_mut(picker).unwrap() = json!(options);
        assert_eq!(
            Surface::new(&picker_card).is_ok(),
            (1..=25).contains(&count),
            "{count} options"
        );
    }

    let surface = Surface::new(&cases[0]["create"]).unwrap();
    for (length, accepted) in [(0, false), (1, true), (100, true), (101, false)] {
        assert_eq!(
            surface.render(|id| id[..1].repeat(length)).is_ok(),
            accepted
        );
    }
    assert!(surface.render(|_| "duplicate".into()).is_err());
}
