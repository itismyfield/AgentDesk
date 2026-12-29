use crate::domain::message_split::{discord_message_units, split_message_with_limit};
use serde_json::Value;

pub(super) fn render_markdown(container: &Value) -> Vec<String> {
    const PREFIX: &str = "-# 📇 카드 텍스트 보기\n";
    fn collect<'a>(node: &'a Value, out: &mut Vec<&'a str>) {
        for path in [
            "/content",
            "/label",
            "/placeholder",
            "/items/0/media/url",
            "/media/url",
            "/url",
            "/description",
        ] {
            if let Some(text) = node.pointer(path).and_then(Value::as_str) {
                out.push(text);
            }
        }
        for key in ["components", "options", "groups"] {
            for child in node[key].as_array().into_iter().flatten() {
                collect(child, out);
            }
        }
        if let Some(button) = node.get("accessory") {
            collect(button, out);
        }
    }
    let mut lines = Vec::new();
    collect(container, &mut lines);
    split_message_with_limit(&lines.join("\n"), 2000 - discord_message_units(PREFIX))
        .into_iter()
        .map(|chunk| format!("{PREFIX}{chunk}"))
        .collect()
}
