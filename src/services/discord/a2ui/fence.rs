use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::Surface;

pub struct DetectedSurface<'a> {
    pub block_index: usize,
    pub surface: Surface,
    pub original_json: &'a str,
    pub fence_range: Range<usize>,
}

pub struct DetectedReply<'a> {
    pub(super) body: &'a str,
    blocks: Vec<DetectedSurface<'a>>,
}

impl<'a> DetectedReply<'a> {
    pub fn blocks(&self) -> &[DetectedSurface<'a>] {
        &self.blocks
    }

    /// The single body piece to use when removing the fences leaves only whitespace.
    pub fn notice(&self) -> Option<&'static str> {
        let mut start = 0;
        for block in &self.blocks {
            if !self.body[start..block.fence_range.start].trim().is_empty() {
                return None;
            }
            start = block.fence_range.end;
        }
        self.body[start..]
            .trim()
            .is_empty()
            .then_some("-# 아래에 응답이 이어집니다.")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CreateSurfaceEnvelope {
    version: String,
    create_surface: Value,
}

/// Detect every top-level A2UI fence in source order, rejecting the reply if any fails validation.
pub fn detect_surfaces(body: &str) -> Option<DetectedReply<'_>> {
    let mut blocks = Vec::new();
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
        blocks.push(DetectedSurface {
            block_index: blocks.len(),
            surface,
            original_json,
            fence_range: range,
        });
    }
    (!blocks.is_empty()).then_some(DetectedReply { body, blocks })
}
