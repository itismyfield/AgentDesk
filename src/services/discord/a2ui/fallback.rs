use crate::domain::message_split::{discord_message_units, split_message_with_limit};
use serde_json::Value;

pub(super) fn render_markdown(container: &Value) -> Vec<String> {
    const PREFIX: &str = "-# 📇 카드 텍스트 보기\n";
    fn collect(node: &Value, out: &mut Vec<String>) {
        for key in ["content", "label", "placeholder"] {
            if let Some(s) = node[key].as_str() {
                out.push(s.to_owned());
            }
        }
        if let Some(url) = node.pointer("/items/0/media/url").and_then(Value::as_str) {
            out.push(url.to_owned());
        }
        for key in ["components", "options"] {
            if let Some(children) = node[key].as_array() {
                for child in children {
                    collect(child, out);
                }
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
