use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::Surface;

pub struct DetectedSurface<'a> {
    pub surface: Surface,
    pub original_json: &'a str,
    pub fence_range: Range<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CreateSurfaceEnvelope {
    version: String,
    create_surface: Value,
}

/// Detect a single closed A2UI fence at the start of a Markdown line.
pub fn detect_surface(body: &str) -> Option<DetectedSurface<'_>> {
    let mut detected = None;
    for (event, range) in Parser::new(body).into_offset_iter() {
        if range.start != 0 && body.as_bytes()[range.start - 1] != b'\n' {
            continue;
        }
        if let Event::Start(Tag::BlockQuote) = &event {
            // Discord's multiline quote consumes the rest of the message.
            if body[range.start..]
                .strip_prefix(">>>")
                .is_some_and(|tail| tail.is_empty() || tail.starts_with([' ', '\t', '\r', '\n']))
            {
                break;
            }
        }
        let Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) = event else {
            continue;
        };
        if info.as_ref() != "a2ui" {
            continue;
        }
        let (opening, contents) = body[range.clone()].split_once('\n')?;
        if opening.trim_end_matches([' ', '\t', '\r']) != "```a2ui" {
            continue;
        }
        if detected.is_some() {
            return None;
        }
        let closing_start = contents.rfind('\n')? + 1;
        let (original_json, closing) = contents.split_at(closing_start);
        if !closing.starts_with("```") || !closing.trim_end_matches(' ').bytes().all(|b| b == b'`')
        {
            return None;
        }
        let envelope: CreateSurfaceEnvelope = serde_json::from_str(original_json).ok()?;
        let surface = Surface::new(&Value::Object(Map::from_iter([
            ("version".into(), Value::String(envelope.version)),
            ("createSurface".into(), envelope.create_surface),
        ])))
        .ok()?;
        detected = Some(DetectedSurface {
            surface,
            original_json,
            fence_range: range,
        });
    }
    detected
}
