use super::control::Face;
use super::layout::{Layout, Part, Widget};
use crate::domain::message_split::split_message_with_limit;

pub(super) fn markdown(layout: &Layout<'_>) -> Vec<String> {
    const PREFIX: &str = "-# 📇 카드 텍스트 보기\n";
    fn widget<'a>(item: &'a Widget, layout: &'a Layout<'_>, lines: &mut Vec<&'a str>) {
        match item {
            Widget::Control(i) => match &layout.mounted[*i].face {
                Face::Button { label, .. } => lines.push(label),
                Face::Picker { label, options, .. } => {
                    lines.extend(label.as_deref());
                    for option in options {
                        lines.push(&option.label);
                        lines.extend(option.description.as_deref());
                    }
                }
            },
            Widget::Link { url, label } => lines.extend([label.as_str(), url.as_str()]),
            Widget::Overflow(items) => {
                for item in items {
                    widget(item, layout, lines);
                }
            }
            Widget::Thumbnail(url) => lines.push(url),
        }
    }
    let mut lines = Vec::new();
    for part in &layout.parts {
        match part {
            Part::Text(text) => lines.push(text.as_str()),
            Part::Section { text, accessory } => {
                lines.push(text);
                widget(accessory, layout, &mut lines);
            }
            Part::Row(items) => {
                for item in items {
                    widget(item, layout, &mut lines);
                }
            }
            Part::Gallery { url, .. } => lines.push(url),
            Part::Divider | Part::Chart(_) | Part::Details(_) => {}
        }
    }
    split_message_with_limit(&lines.join("\n"), 2000 - PREFIX.encode_utf16().count())
        .into_iter()
        .map(|chunk| format!("{PREFIX}{chunk}"))
        .collect()
}
