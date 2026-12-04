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
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../../../../tests/fixtures/a2ui/cases.json")).unwrap();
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
