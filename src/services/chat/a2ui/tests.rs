use super::{CATALOG, Control, Phase, Surface, SurfaceError};
use crate::services::chat::discord_a2ui::{card as render_card, modal_data, render, unbounded};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

const CASES: &str = include_str!("../../../../tests/fixtures/a2ui/cases.json");
const ACTION_TIME: DateTime<Utc> = DateTime::UNIX_EPOCH;

fn fixture_id(id: &str) -> String {
    format!("a2ui:{id}")
}

fn fixture_click(surface: &mut Surface, input: &Value) -> Result<Value, SurfaceError> {
    let mut controls = render(surface, fixture_id)?.controls;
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
        let create = |v: &Value| {
            if v["createSurface"]["catalogId"] == super::OPENUI {
                Surface::publication(v)
            } else {
                Surface::new(v)
            }
        };
        let mut surface = create(&case["create"]).unwrap_or_else(|err| panic!("{name}: {err}"));
        for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            let op = step[0].as_str().unwrap();
            let at = format!("{name}, step {} ({op})", index + 1);
            match op {
                "message" => {
                    let rendered =
                        render(&surface, fixture_id).unwrap_or_else(|err| panic!("{at}: {err}"));
                    assert_eq!(
                        serde_json::to_value(rendered.message).unwrap(),
                        step[1],
                        "{at}"
                    );
                }
                "model" => assert_eq!(surface.model(), &step[1], "{at}"),
                "restore" => {
                    let saved = serde_json::to_string(&surface.snapshot()).unwrap();
                    surface = create(&serde_json::from_str(&saved).unwrap())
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
    assert_eq!((cases.len(), count), (6, 60));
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
    let message = serde_json::to_value(render(&surface, fixture_id).unwrap().message).unwrap();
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
fn card_fold_preserves_content_at_discord_limits() {
    for (items, choices, size, extra, fits) in [
        (10, 8, 10, 18, true),
        (11, 1, 10, 0, false),
        (1, 9, 10, 0, false),
        (1, 1, 4000, 0, true),
        (1, 1, 4001, 0, false),
        (10, 8, 10, 19, false),
    ] {
        let mut ids = vec![];
        let mut nodes = vec![];
        for i in 0..items {
            let id = format!("d{i}");
            nodes.push(json!({"id":id,"component":"Details","summary":"More","text":"가".repeat(size),"open":true}));
            ids.push(id);
        }
        let options: Vec<_> = (0..choices).map(|i| format!("opt{i}")).collect();
        for id in &options {
            nodes.push(
                json!({"id":id,"component":"LinkButton","label":id,"url":"https://example.org"}),
            );
        }
        nodes.push(json!({"id":"menu","component":"Overflow","options":options}));
        ids.push("menu".to_owned());
        for i in 0..extra {
            let id = format!("s{i}");
            nodes.push(json!({"id":id,"component":"Divider"}));
            ids.push(id);
        }
        nodes.push(json!({"id":"root","component":"Card","children":ids}));
        let surface = Surface::publication(&json!({"version":"1.0","createSurface":{
            "surfaceId":"limits","catalogId":super::OPENUI,"components":nodes}}))
        .unwrap();
        let card = render_card(&surface, "test", 0, Phase::Live);
        assert_eq!(card.is_ok(), fits, "{items} {choices} {size} {extra}");
        if fits {
            let body = json!(card.unwrap().message);
            assert_eq!(
                body["components"][0]["components"][0]["items"][0]["expanded"],
                true
            );
        } else {
            let body = surface.fallback().unwrap().join("");
            assert_eq!(body.matches("More").count(), items);
            assert_eq!(body.matches("https://example.org").count(), choices);
            assert_eq!(body.matches('가').count(), items * size);
        }
    }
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
            render(&surface, |id| id[..1].repeat(length)).is_ok(),
            accepted
        );
    }
    assert!(render(&surface, |_| "duplicate".into()).is_err());
    for (links, accepted) in [(2, true), (3, false)] {
        let mut nodes = Vec::new();
        let mut children = Vec::new();
        for i in 0..12 {
            let id = format!("s{i}");
            children.push(id.clone());
            nodes.push(json!({"id":id,"component":"Section","text":"X","image":"https://example.org/i.png"}));
        }
        children.push("row".into());
        let ids: Vec<_> = (0..links).map(|i| format!("l{i}")).collect();
        nodes.push(json!({"id":"root","component":"Card","children":children}));
        nodes.push(json!({"id":"row","component":"Row","children":ids}));
        nodes.extend(ids.iter().map(|id| json!({"id":id,"component":"LinkButton","url":"https://example.org/","label":"Link"})));
        envelope["createSurface"]["catalogId"] = json!(super::OPENUI);
        envelope["createSurface"]["components"] = json!(nodes);
        let card = Surface::publication(&envelope).unwrap();
        let result = render(&card, |_| panic!("passive components have no custom ID"));
        assert_eq!(result.is_ok(), accepted);
        assert!(
            card.fallback()
                .unwrap()
                .concat()
                .contains("https://example.org/i.png")
        );
    }
}

#[test]
fn oversize_surface_posts_fallback() {
    let ids: Vec<_> = (0..41).map(|n| n.to_string()).collect();
    let mut nodes = vec![json!({"id":"root","component":"Column","children":ids})];
    nodes.extend(
        ids.iter()
            .map(|id| json!({"component":"Text","id":id,"text":id})),
    );
    let mut envelope = create_surface_envelope();
    for (components, last) in [
        (json!(nodes), "40"),
        (
            json!([{"component":"Text","id":"root","text":format!("{}x","😀".repeat(2000))}]),
            "x",
        ),
        (
            json!([{"id":"root","component":"ChoicePicker","options":(0..26).map(|n|json!({"label":format!("label{n}"),"value":n.to_string()})).collect::<Vec<_>>(),"value":{"@path":"/v"}}]),
            "label25",
        ),
    ] {
        envelope["createSurface"]["components"] = components;
        envelope["createSurface"]["dataModel"] = json!({"v":[]});
        assert!(Surface::new(&envelope).is_err());
        let card = Surface::posted(&envelope).unwrap();
        let chunks = card.fallback().unwrap();
        assert!(render(&card, fixture_id).is_err());
        assert!(chunks.concat().contains(last));
        assert!(
            chunks.iter().all(
                |s| s.starts_with("-# 📇 카드 텍스트 보기") && s.encode_utf16().count() <= 2000
            )
        );
        if last == "label25" {
            let mut interactive = card.clone();
            let (action, _) = interactive.activate(0, Some(&["25".to_string()])).unwrap();
            assert_eq!(
                action.unwrap()["action"]["context"]["values"],
                json!(["25"])
            );
            let before = interactive.snapshot();
            assert!(
                interactive
                    .activate(0, Some(&["missing".to_string()]))
                    .is_err()
            );
            assert_eq!(interactive.snapshot(), before);
        }
    }
    let fields: Vec<_> = (0..6)
        .map(|n| json!({"id":format!("field{n}"),"label":format!("label{n}"),"type":if n == 0 { "number" } else { "text" }}))
        .collect();
    envelope["createSurface"] = json!({"surfaceId":"form","catalogId":super::OPENUI,
        "components":[{"id":"root","component":"Modal","title":"설문","label":"작성","fields":fields}]});
    let card = Surface::posted(&envelope).unwrap();
    assert!(render_card(&card, "test", 0, Phase::Live).is_err());
    assert!(card.fallback().unwrap().concat().contains("작성"));
    let controls = unbounded(&card, "test", 0).unwrap().controls;
    let Control::Modal { form, .. } = &controls["a2m:test:0:0"] else {
        panic!("app control must keep the form");
    };
    let data = modal_data(form, "a2m:test:0:0");
    let numbers: Vec<_> = form
        .fields
        .iter()
        .filter(|f| f.number)
        .map(|f| f.id.clone())
        .collect();
    assert_eq!(data["components"].as_array().unwrap().len(), 6);
    assert_eq!(numbers.as_slice(), &["field0".to_string()]);
    for invalid in [
        ("id", json!("field0")),
        ("id", json!("")),
        ("required", json!("yes")),
        ("type", json!("unsupported")),
    ] {
        let mut invalid_form = envelope.clone();
        invalid_form["createSurface"]["components"][0]["fields"][5][invalid.0] = invalid.1;
        assert!(Surface::posted(&invalid_form).is_err());
    }
    let mut invalid_number = envelope.clone();
    invalid_number["createSurface"]["components"][0]["fields"][0]["multiline"] = json!(true);
    assert!(Surface::posted(&invalid_number).is_err());

    envelope["createSurface"]["components"][0]["fields"] = json!(
        (0..6)
            .map(|n| select(&format!("choice{n}"), 2))
            .collect::<Vec<_>>()
    );
    let mut choices = Surface::posted(&envelope).unwrap();
    assert!(render_card(&choices, "test", 0, Phase::Live).is_err());
    assert_eq!(unbounded(&choices, "test", 0).unwrap().controls.len(), 6);
    assert!(
        choices
            .activate(5, Some(&["1".to_string()]))
            .unwrap()
            .0
            .is_some()
    );

    envelope["createSurface"]["components"] = json!([{
        "id":"root","component":"Chart","kind":"line","title":"series",
        "labels":["a","b"],"series":[{"name":"score","values":[1,2]}]
    }]);
    let chart = Surface::posted(&envelope).unwrap();
    assert_eq!(unbounded(&chart, "test", 0).unwrap().charts.len(), 1);
    envelope["createSurface"]["components"][0]["labels"] = json!(["a"]);
    assert!(Surface::posted(&envelope).is_err());

    envelope["createSurface"]["components"] = json!([
        {"id":"root","component":"Card","children":["long","button"]},
        {"id":"long","component":"Text","text":"x".repeat(4001)},
        {"id":"button","component":"Button","child":"label","action":{"event":{"name":"go","context":{"empty":null}}}},
        {"id":"label","component":"Text","text":"Go"}
    ]);
    assert!(Surface::posted(&envelope).is_err());
    envelope["createSurface"]["components"][2]["action"]["event"]["context"] = json!({"answer":1});
    let mut interactive = Surface::posted(&envelope).unwrap();
    assert!(render_card(&interactive, "test", 0, Phase::Live).is_err());
    let (action, _) = interactive.activate(0, None).unwrap();
    assert_eq!(action.unwrap()["action"]["context"], json!({"answer":1}));

    let mut bounded = create_surface_envelope();
    bounded["createSurface"]["components"][0]["text"] = json!("");
    let available = super::CARD_BYTES - bounded.to_string().len();
    bounded["createSurface"]["components"][0]["text"] = json!("a".repeat(available));
    assert_eq!(bounded.to_string().len(), super::CARD_BYTES);
    assert!(Surface::posted(&bounded).is_ok());
    bounded["createSurface"]["components"][0]["text"] = json!("a".repeat(available + 1));
    assert!(Surface::posted(&bounded).is_err());
}

#[test]
fn answer_blocks_smoke() {
    use super::blocks::answer_blocks;
    let table = "| 구분 | 값 |\n| --- | --- |\n| 가 | 12 |";
    let tasks = "- [x] 첫째\n- [ ] 둘째";
    let source = format!("시작\n\n{table}\n\n{tasks}\n\n이 순서가 맞나요?");
    let display = answer_blocks(&source, &[]);
    assert_eq!(
        display,
        "시작\n\n-# 구분 · 값\n**가**\n12\n\n✅ 첫째\n⬜ 둘째\n\n이 순서가 맞나요?"
    );
    assert_eq!(answer_blocks(&display, &[]), display);
    let shown = json!({"component":"Table","headers":["구분","값"],"rows":[["가","12"]]});
    let repeated = format!("{source}\n\n{}", table.replace("12", "34"));
    assert_eq!(
        answer_blocks(&repeated, &[shown]),
        "시작\n\n✅ 첫째\n⬜ 둘째\n\n이 순서가 맞나요?\n\n-# 구분 · 값\n**가**\n34"
    );
    let bold = answer_blocks("| 항목 | 상태 |\n| --- | --- |\n| **배포** | 완료 |", &[]);
    assert_eq!(bold, "-# 항목 · 상태\n**배포**\n완료");
    let code = answer_blocks("| 경로 | 설명 |\n| --- | --- |\n| `src/*.rs` | 원본 |", &[]);
    assert_eq!(code, "-# 경로 · 설명\n`src/*.rs`\n원본");
    let inline = answer_blocks("Key | Value\n--- | ---\n`port` | **on**", &[]);
    assert_eq!(inline, "-# Key · Value\n`port`\n**on**");
    let empty = answer_blocks(
        "| 이름 | 경로 | 비고 |\n| --- | --- | --- |\n| | src/main.rs | |\n| 나 | | - |",
        &[],
    );
    assert_eq!(
        empty,
        "-# 이름 · 경로 · 비고\n**(빈칸)**\nsrc/main.rs · (빈칸)\n**나**\n(빈칸) · -"
    );
    let ascii = answer_blocks("| A | B |\n|---|---|\n| a\\|b | |", &[]);
    assert_eq!(ascii, "```\nA   | B     \n------------\na|b | (빈칸)\n```");
    for original in [
        format!("```md\n{table}\n{tasks}\n```"),
        format!("> {}", table.replace('\n', "\n> ")),
        format!("{table}\n| 부족 |"),
        format!("{table}\n| 셋 | 4 | 5 |"),
        format!("{table}\n\n{}", "😀".repeat(2000)),
        format!("{table}\n\n{}", "- [ ] 준비\n".repeat(41)),
        "- 일반 목록\n- 다른 항목".to_owned(),
    ] {
        assert_eq!(answer_blocks(&original, &[]), original);
    }
}

#[test]
fn korean_two_column_table_uses_mobile_labels() {
    let card=Surface::publication(&json!({"version":"1.0","createSurface":{"surfaceId":"report","catalogId":super::OPENUI,
        "components":[{"id":"root","component":"Table","headers":["ID","상태"],"rows":[["A","완료"],["항목","OK"]]}]}})).unwrap();
    let rendered = render_card(&card, "t", 0, Phase::Live).unwrap();
    let two = super::text(&rendered.message.components[0]["components"][0]["content"]).unwrap();
    let rows = json!([["A**\nB", "a", "", "b"], ["C", "c", "d\ne", "f"]]);
    let headers = json!(["구분", "명령", "설명", "시점"]);
    let four = super::table::table(&headers, &rows).unwrap();
    let check = |body: &str, title: &str| {
        assert!(body.starts_with(&format!("-# {title}\n")));
        for label in title.split(" · ") {
            assert_eq!(body.matches(label).count(), 1, "{body}");
        }
    };
    for (value, expected) in [
        ("-", r"\-"),
        ("*", r"\*"),
        ("+", r"\+"),
        ("#", r"\#"),
        (">", r"\>"),
        ("12.", r"12\."),
        ("**강조**", "**강조**"),
    ] {
        let body =
            super::table::markdown_table(&headers, &json!([["항목", value, "내용", "오늘"]]))
                .unwrap();
        assert!(
            body.ends_with(&format!("\n{expected} · 내용 · 오늘")),
            "{body}"
        );
    }
    check(two, "ID · 상태");
    check(&four, "구분 · 명령 · 설명 · 시점");
    assert!(two.contains("**A**\n완료") && two.contains("**항목**\nOK"));
    assert!(four.contains("**A\\*\\* B**\na · - · b"));
    assert!(four.contains("**C**\nc · d e · f"));
}

fn modal_card(fields: Value, parent: Value) -> Result<Surface, SurfaceError> {
    let mut nodes = vec![
        json!({"id":"ask","component":"Modal","title":"의견","label":"입력","fields":fields}),
        json!({"id":"go","component":"Button","child":"label","action":{"event":{"name":"go"}}}),
        json!({"id":"label","component":"Text","text":"Go"}),
    ];
    if parent.is_null() {
        nodes[0]["id"] = json!("root");
    } else {
        nodes.push(parent);
    }
    let surface = Surface::publication(&json!({"version":"1.0","createSurface":{
        "surfaceId":"survey","catalogId":super::OPENUI,"components":nodes}}))?;
    render_card(&surface, "t", 0, Phase::Live)?;
    Surface::publication(&surface.snapshot())
}

fn select(id: &str, count: usize) -> Value {
    let options: Vec<_> = (0..count)
        .map(|n| json!({"label":format!("option {n}"),"value":n.to_string()}))
        .collect();
    json!({"id":id,"label":"사유","type":"select","options":options})
}

#[test]
fn modal_select_fields_become_card_menus() {
    let comment = json!({"id":"comment","label":"내용"});
    let kinds = |surface: &Surface| {
        let card = render_card(surface, "t", 0, Phase::Live).unwrap();
        let mut kinds = Vec::new();
        for part in card.message.components[0]["components"].as_array().unwrap() {
            let inner = part["components"].as_array().into_iter().flatten();
            let text = (part["type"] == 10).then_some(part);
            for item in text.into_iter().chain(inner).chain(part.get("accessory")) {
                kinds.push(item["type"].as_u64().unwrap());
            }
        }
        kinds
    };
    let row = json!({"id":"root","component":"Row","children":["ask","go"]});
    let list =
        json!({"id":"root","component":"List","items":["first",{"text":"second","action":"ask"}]});
    for (parent, mixed, only) in [
        (Value::Null, vec![3, 2], vec![3]),
        (row, vec![3, 2, 2], vec![3, 2]),
        (list, vec![10, 3, 10, 2], vec![10, 10, 3]),
    ] {
        let form = modal_card(json!([select("reason", 2), comment]), parent.clone()).unwrap();
        assert_eq!(kinds(&form), mixed);
        let controls = render_card(&form, "t", 0, Phase::Live).unwrap().controls;
        let modal = controls.values().find_map(|control| match control {
            Control::Modal { form, .. } => Some(modal_data(form, "a2m:t:0:1")),
            _ => None,
        });
        let modal = modal.unwrap();
        let rows = modal["components"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["components"][0]["custom_id"], "comment");

        let mut menu = modal_card(json!([select("reason", 2)]), parent).unwrap();
        assert_eq!(kinds(&menu), only);
        let (action, _) = menu.activate(0, Some(&["1".to_owned()])).unwrap();
        assert_eq!(action.unwrap()["action"]["context"]["values"], json!(["1"]));
    }
}

#[test]
fn modal_select_rejects_invalid_forms() {
    let comment = json!({"id":"comment","label":"내용"});
    let six: Vec<_> = (0..6).map(|n| select(&n.to_string(), 2)).collect();
    for fields in [
        json!([select("reason", 0), comment]),
        json!([select("reason", 26), comment]),
        json!([select("comment", 2), comment]),
        json!([select("reason", 2), select("reason", 2)]),
        json!(six),
    ] {
        assert!(modal_card(fields, Value::Null).is_err());
    }
    let two = json!([select("a", 2), select("b", 2)]);
    for (component, flag, fields) in [
        ("Modal", json!("no"), two),
        ("Button", json!(false), json!([])),
    ] {
        let nodes = json!([{"id":"root","component":"Card","children":["bad","ok"]},
            {"id":"ok","component":"Text","text":"본문"},
            {"id":"bad","component":component,"title":"의견","label":"입력",
                "oneShot":flag,"selections":[],"fields":fields}]);
        let surface = Surface::publication(&json!({"version":"1.0","createSurface":{
            "surfaceId":"survey","catalogId":super::OPENUI,"components":nodes}}));
        assert!(
            surface
                .and_then(|s| render_card(&s, "t", 0, Phase::Live))
                .is_err(),
            "{component}"
        );
    }
}

#[test]
fn modal_select_choices_reach_submission() {
    let mut many = select("many", 3);
    many["variant"] = json!("multipleSelection");
    let mut one = select("one", 2);
    (many["required"], one["required"]) = (json!(false), json!(false));
    let mut form = modal_card(json!([many, one, {"id":"c","label":"내용"}]), Value::Null).unwrap();
    for expected in [
        json!({"many":[],"one":null}),
        json!({"many":["0","2"],"one":null}),
    ] {
        let controls = render_card(&form, "t", 0, Phase::Live).unwrap().controls;
        assert!(controls.values().any(|control| matches!(control,
            Control::Modal { selections, ready: true, .. } if json!(selections) == expected)));
        form.activate(0, Some(&["0".to_owned(), "2".to_owned()]))
            .unwrap();
    }

    let mut card = modal_card(json!([select("a", 2), select("b", 2)]), Value::Null).unwrap();
    card.one_shot = Some(true);
    let (action, close) = card.activate(0, Some(&["1".to_owned()])).unwrap();
    assert!(action.is_some() && !close);
}

fn click_card_button(picker: Option<&str>, event: Value) -> Value {
    let mut children = Vec::new();
    let mut nodes = vec![
        json!({"id":"go","component":"Button","child":"label","action":{"event":event}}),
        json!({"id":"label","component":"Text","text":"Go"}),
    ];
    if let Some(kind) = picker {
        for id in ["first", "second"] {
            children.push(id);
            nodes.push(json!({
                "id":id,"component":kind,"variant":"multipleSelection","submitOnSelect":false,
                "value":{"@path":format!("/{id}")},
                "options":[{"label":"A","value":"a"},{"label":"B","value":"b"}]
            }));
        }
    }
    let button = children.len();
    children.push("go");
    nodes.push(json!({"id":"root","component":"Column","children":children}));
    let mut card = Surface::publication(&json!({"version":"1.0","createSurface":{
        "surfaceId":"survey","catalogId":super::OPENUI,"components":nodes,
        "dataModel":{"first":[],"second":[],"topic":"food"}
    }}))
    .unwrap();
    for index in 0..button {
        let (action, _) = card
            .activate(index, Some(&["a".into(), "b".into()]))
            .unwrap();
        assert!(action.is_none());
        card = Surface::publication(&card.snapshot()).unwrap();
    }
    card.activate(button, None).unwrap().0.unwrap()["action"]["context"].clone()
}

#[test]
fn button_defaults_to_saved_selections() {
    for kind in ["ChoicePicker", "Select"] {
        assert_eq!(
            click_card_button(Some(kind), json!({"name":"go"})),
            json!({"first":["a","b"],"second":["a","b"],"topic":"food"})
        );
    }
}

#[test]
fn button_preserves_explicit_context() {
    let event = json!({"name":"go","context":{"picked":{"@path":"/first"}}});
    assert_eq!(
        click_card_button(Some("Select"), event),
        json!({"picked":["a","b"]})
    );
}

#[test]
fn button_without_picker_defaults_to_empty_context() {
    assert_eq!(click_card_button(None, json!({"name":"go"})), json!({}));
}

fn choice_card(control: Value) -> (Surface, String) {
    let card = Surface::publication(&json!({"version":"1.0","createSurface":{
        "surfaceId":"survey","catalogId":super::OPENUI,"dataModel":{"a":["v","w"],"ab":["v"]},
        "components":[{"id":"root","component":"Column","children":["a","ab","go"]},
            {"id":"a","component":"Select","variant":"multipleSelection","value":{"@path":"/a"},
                "options":[{"label":"서울","value":"v"},{"label":"부산","value":"w"}]},
            {"id":"ab","component":"Select","value":{"@path":"/ab"},"options":[{"label":"대전","value":"v"}]},
            {"id":"label","component":"Text","text":"보내기"},control]}}))
    .unwrap();
    let sent = render_card(&card, "t", 1, Phase::Pressed("보냄", 2)).unwrap();
    let parts = sent.message.components[0]["components"].as_array().unwrap();
    let line = parts.last().unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned();
    (card, line)
}

fn context_button(context: Value) -> Value {
    json!({"id":"go","component":"Button","child":"label",
        "action":{"event":{"name":"go","context":context}}})
}

#[test]
fn sent_line_names_only_the_choices_the_control_sends() {
    let form = json!({"id":"go","component":"Modal","title":"의견","label":"보내기",
        "fields":[{"id":"note","label":"내용"}]});
    for (control, line) in [
        (
            context_button(json!({"picked":{"@path":"/a"}})),
            "보냄 · 서울, 부산",
        ),
        (
            context_button(json!({"all":{"@path":"/"}})),
            "보냄 · 서울, 부산, 대전",
        ),
        (context_button(json!({"kind":"fixed"})), "보냄 · 보내기"),
        (form, "보냄 · 보내기"),
    ] {
        assert_eq!(choice_card(control).1, line);
    }
}

#[test]
fn scalar_selection_context_keeps_the_sent_label() {
    for (path, value, sent) in [("/a/0", "v", "보냄 · 서울"), ("/a/1", "w", "보냄 · 부산")]
    {
        let (mut card, line) = choice_card(context_button(json!({"city":{"@path":path}})));
        let (action, _) = card.activate(2, None).unwrap();
        assert_eq!(action.unwrap()["action"]["context"], json!({"city":value}));
        assert_eq!(line, sent);
    }
}

#[test]
fn copy_button_preserves_hidden_text_without_action_and_shares_card_index() {
    let raw = format!("  첫 줄\n`markdown`\r\n{}  ", "😀".repeat(2500));
    let envelope = json!({"version":"1.0","createSurface":{
        "surfaceId":"copy","catalogId":super::OPENUI,"oneShot":true,
        "components":[
            {"id":"root","component":"Card","children":["copy","submit"]},
            {"id":"copy","component":"CopyButton","label":"복사","text":{"@path":"/payload"},"variant":"primary"},
            {"id":"submit","component":"Button","child":"label","action":{"event":{"name":"send"}}},
            {"id":"label","component":"Text","text":"보내기"}
        ],
        "dataModel":{"payload":raw}
    }});
    let mut surface = Surface::posted(&envelope).unwrap();
    let before = surface.snapshot();
    let rendered = render_card(&surface, "sample", 4, Phase::Live).unwrap();
    let message = serde_json::to_value(rendered.message).unwrap();
    let copy = &message["components"][0]["components"][0]["components"][0];
    assert_eq!(
        *copy,
        json!({"type":2,"style":1,"label":"복사","custom_id":"a2y:sample:4:0"})
    );
    let controls = rendered.controls;
    assert!(matches!(&controls["a2y:sample:4:0"], Control::Copy { text } if text == &raw));
    assert!(matches!(
        &controls["a2c:sample:4:1"],
        Control::Button { .. }
    ));
    assert_eq!(surface.index_of("copy"), Some(0));
    assert_eq!(surface.index_of("submit"), Some(1));
    for selection in [None, Some(&["x".to_owned()][..])] {
        assert!(surface.activate(0, selection).is_err());
        assert_eq!(surface.snapshot(), before);
    }
    let (action, closed) = surface.activate(1, None).unwrap();
    assert!(closed);
    assert_eq!(action.unwrap()["action"]["sourceComponentId"], "submit");
    assert!(!message.to_string().contains("markdown"));
    assert!(!surface.fallback().unwrap().join("\n").contains("markdown"));

    for (field, value) in [
        ("text", json!("")),
        ("text", json!(42)),
        ("action", json!({"event":{"name":"leak"}})),
        ("oneShot", json!(false)),
        ("style", json!("unknown")),
        ("label", json!("")),
    ] {
        let mut invalid = envelope.clone();
        invalid["createSurface"]["components"][1][field] = value;
        assert!(Surface::posted(&invalid).is_err());
    }
    for wrapper in [
        json!({"id":"root","component":"Row","children":["copy","submit"]}),
        json!({"id":"root","component":"List","items":[{"text":"항목","action":"copy"},{"text":"다음","action":"submit"}]}),
        json!({"id":"root","component":"Overflow","options":["copy","submit"]}),
    ] {
        let mut grouped = envelope.clone();
        grouped["createSurface"]["components"][0] = wrapper;
        let grouped = Surface::posted(&grouped).unwrap();
        let rendered = render_card(&grouped, "sample", 4, Phase::Live).unwrap();
        assert!(
            matches!(&rendered.controls["a2y:sample:4:0"], Control::Copy { text } if text == &raw)
        );
        assert!(matches!(
            &rendered.controls["a2c:sample:4:1"],
            Control::Button { .. }
        ));
        let rendered = serde_json::to_value(rendered.message).unwrap().to_string();
        assert!(rendered.contains("a2y:sample:4:0") && !rendered.contains("markdown"));
    }
    let mut missing = envelope.clone();
    missing["createSurface"]["components"][1]
        .as_object_mut()
        .unwrap()
        .remove("text");
    assert!(Surface::posted(&missing).is_err());
    let mut too_large = envelope.clone();
    too_large["createSurface"]["dataModel"]["payload"] = json!("x".repeat(super::CARD_BYTES));
    assert!(Surface::posted(&too_large).is_err());
    assert!(Surface::publication(&too_large).is_err());
    let snapshot = surface.snapshot();
    assert!(
        surface
            .apply(&json!({"version":"1.0","updateDataModel":{
                "surfaceId":"copy","path":"/payload","value":"x".repeat(super::CARD_BYTES)
            }}))
            .is_err()
    );
    assert_eq!(surface.snapshot(), snapshot);
    let mut wrong_catalog = envelope;
    wrong_catalog["createSurface"]["catalogId"] = json!(CATALOG);
    assert!(Surface::posted(&wrong_catalog).is_err());
}

#[test]
fn prompt_text_preserves_non_duplicate_explicit_context_with_user_message() {
    let mut deploy = Surface::publication(&json!({"version":"1.0","createSurface":{
        "surfaceId":"deploy-targets","catalogId":super::OPENUI,
        "components":[
            {"id":"root","component":"Card","children":["approve-staging","approve-prod"]},
            {"id":"approve-staging","component":"Button","child":"label-staging","action":{"event":{
                "name":"approve_deploy","userMessage":"배포를 승인합니다","context":{"target":"staging"}
            }}},
            {"id":"label-staging","component":"Text","text":"승인"},
            {"id":"approve-prod","component":"Button","child":"label-prod","action":{"event":{
                "name":"approve_deploy","userMessage":"배포를 승인합니다","context":{"target":"production"}
            }}},
            {"id":"label-prod","component":"Text","text":"승인"}
        ]
    }}))
    .unwrap();
    let staging_action = deploy.activate(0, None).unwrap().0.unwrap();
    let prod_action = deploy.activate(1, None).unwrap().0.unwrap();
    let staging = deploy.prompt_text(0, &staging_action).unwrap();
    let prod = deploy.prompt_text(1, &prod_action).unwrap();
    assert_eq!(staging, "배포를 승인합니다 (target: staging)");
    assert_eq!(prod, "배포를 승인합니다 (target: production)");
    assert_ne!(staging, prod);

    let press_single = |model: Value, event: Value| {
        let mut surface = Surface::publication(&json!({"version":"1.0","createSurface":{
            "surfaceId":"single-btn","catalogId":super::OPENUI,"dataModel":model,
            "components":[
                {"id":"root","component":"Card","children":["btn"]},
                {"id":"btn","component":"Button","child":"label","action":{"event":event}},
                {"id":"label","component":"Text","text":"승인"}
            ]
        }}))
        .unwrap();
        let action = surface.activate(0, None).unwrap().0.unwrap();
        surface.prompt_text(0, &action).unwrap()
    };

    assert_eq!(
        press_single(
            json!({}),
            json!({
                "name":"approve_deploy",
                "userMessage":"staging 배포를 승인합니다",
                "context":{"target":"staging","release":"v2.1"}
            }),
        ),
        "staging 배포를 승인합니다 (release: v2.1)"
    );
    assert_eq!(
        press_single(
            json!({}),
            json!({
                "name":"approve_deploy",
                "userMessage":"staging에 배포를 승인합니다",
                "context":{"target":"staging"}
            }),
        ),
        "staging에 배포를 승인합니다"
    );
    assert_eq!(
        press_single(
            json!({"status":"Ready"}),
            json!({
                "name":"submit",
                "userMessage":{"@path":"/status"},
                "context":{"item":{"kind":"note"},"status":{"@path":"/status"}}
            }),
        ),
        "Ready (item: kind: note)"
    );
    assert_eq!(
        press_single(
            json!({}),
            json!({
                "name":"approve_deploy",
                "userMessage":"prod-canary v2 배포 승인",
                "context":{"target":"prod","step":2,"force":true}
            }),
        ),
        "prod-canary v2 배포 승인 (force: true, step: 2, target: prod)"
    );

    let mut with_picker = Surface::publication(&json!({"version":"1.0","createSurface":{
        "surfaceId":"deploy-picker","catalogId":super::OPENUI,
        "dataModel":{"cities":["v-seoul"]},
        "components":[
            {"id":"root","component":"Card","children":["pick","go"]},
            {"id":"pick","component":"Select","submitOnSelect":false,"value":{"@path":"/cities"},
                "options":[{"label":"서울","value":"v-seoul"},{"label":"부산","value":"v-busan"}]},
            {"id":"go","component":"Button","child":"label","action":{"event":{
                "name":"deploy_city","userMessage":"배포를 승인합니다",
                "context":{"cities":{"@path":"/cities"},"target":"staging"}
            }}},
            {"id":"label","component":"Text","text":"승인"}
        ]
    }}))
    .unwrap();
    let action = with_picker.activate(1, None).unwrap().0.unwrap();
    assert_eq!(
        with_picker.prompt_text(1, &action).as_deref(),
        Some("배포를 승인합니다: 서울 (target: staging)")
    );
}
