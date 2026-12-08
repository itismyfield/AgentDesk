// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravityEditLocation.ts
//! agy reports replacements as bare old/new snippets. Each chunk is placed at its unique match
//! in the pre-edit file; chunks that cannot all be placed are labeled as snippets.
//! Hunks come from a common-prefix/suffix line diff in place of jsdiff's Myers diff.

use std::path::Path;

use serde_json::{Map, Value};

const PRE_EDIT_FILE_LIMIT: u64 = 1024 * 1024;
/// One budget of changed lines covers every chunk in a call.
const EDIT_DIFF_BUDGET: usize = 1_000;
const EDIT_TEXT_BUDGET: usize = 256 * 1024;
const SNIPPET_LABEL: &str = " snippet, line unknown";
const CONTEXT: usize = 4;

/// The runtime accepts edit arguments in either casing.
const PASCAL_KEYS: [(&str, &str); 5] = [
    ("replacement_chunks", "ReplacementChunks"),
    ("target_content", "TargetContent"),
    ("replacement_content", "ReplacementContent"),
    ("start_line", "StartLine"),
    ("end_line", "EndLine"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditPatch {
    Patch(String),
    /// Too large or too uncertain to preview; the turn's checkpoint diff still shows it.
    Omitted,
}

/// True when no chunk could be placed; a patch never mixes placed and unplaced chunks.
pub fn is_snippet_patch(patch: &str) -> bool {
    patch
        .lines()
        .find(|line| line.starts_with("@@ ") && line[3..].contains(" @@"))
        .is_some_and(|line| line.ends_with(SNIPPET_LABEL))
}

/// Like the runtime, a present PascalCase value wins over its snake_case alias.
fn pascal_keys(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(pascal_keys).collect()),
        Value::Object(fields) => {
            let mut result = Map::new();
            for (key, entry) in fields {
                match PASCAL_KEYS.iter().find(|(snake, _)| *snake == key.as_str()) {
                    None => {
                        result
                            .entry(key.clone())
                            .or_insert_with(|| pascal_keys(entry));
                    }
                    Some((_, pascal)) if fields.get(*pascal).is_none_or(Value::is_null) => {
                        result.insert((*pascal).to_owned(), pascal_keys(entry));
                    }
                    Some(_) => {}
                }
            }
            Value::Object(result)
        }
        other => other.clone(),
    }
}

/// The runtime reads a missing, 0 or invalid line as unspecified.
fn line_of(value: Option<&Value>) -> Option<usize> {
    let number = value?.as_f64()?;
    (number >= 1.0 && number.fract() == 0.0).then_some(number as usize)
}

struct Chunk {
    target: String,
    replacement: String,
    start: Option<usize>,
    end: Option<usize>,
}

fn chunk_of(value: &Value) -> Option<Chunk> {
    Some(Chunk {
        target: value.get("TargetContent")?.as_str()?.to_owned(),
        replacement: value.get("ReplacementContent")?.as_str()?.to_owned(),
        start: line_of(value.get("StartLine")),
        end: line_of(value.get("EndLine")),
    })
}

/// replace_file_content sends one chunk at the top level; multi_replace_file_content a list.
fn chunks_of(raw_input: &Value) -> Option<Vec<Chunk>> {
    let input = pascal_keys(raw_input);
    let listed = input
        .get("ReplacementChunks")
        .and_then(Value::as_array)
        .filter(|chunks| !chunks.is_empty())
        .and_then(|chunks| chunks.iter().map(chunk_of).collect());
    listed.or_else(|| chunk_of(&input).map(|chunk| vec![chunk]))
}

/// Reads a small file for snippet matching; edits to large or unreadable files stay unlocated.
pub fn read_pre_edit_file(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    (meta.is_file() && meta.len() <= PRE_EDIT_FILE_LIMIT)
        .then(|| std::fs::read_to_string(path).ok())
        .flatten()
}

/// The line of the snippet's only match starting within `from..=to`, if it spans whole lines.
fn unique_start_line(text: Option<&str>, snippet: &str, from: usize, to: usize) -> Option<usize> {
    let text = text?;
    if snippet.is_empty() {
        return None;
    }
    let mut found: Option<(usize, bool)> = None;
    let (mut line, mut line_start) = (1usize, 0usize);
    let mut search = 0usize;
    while let Some(at) = text.get(search..).and_then(|rest| rest.find(snippet)) {
        let index = search + at;
        search = index + text[index..].chars().next().map_or(1, char::len_utf8);
        line += text[line_start..index].matches('\n').count();
        if let Some(last) = text[..index].rfind('\n') {
            line_start = last + 1;
        }
        if line > to {
            break;
        }
        if line < from {
            continue;
        }
        if found.is_some() {
            return None;
        }
        let end = index + snippet.len();
        let whole = index == line_start
            && (end == text.len() || snippet.ends_with('\n') || text[end..].starts_with('\n'));
        found = Some((line, whole));
    }
    found.filter(|(_, whole)| *whole).map(|(line, _)| line)
}

#[derive(Clone, Debug)]
struct Hunk {
    old_start: usize,
    old_lines: usize,
    new_start: usize,
    new_lines: usize,
    lines: Vec<String>,
}

/// A target without its newline keeps the line's own newline, on both sides.
fn snippet_hunks(old: &str, new: &str, budget: usize) -> Option<Vec<Hunk>> {
    let before = old.replace("\r\n", "\n");
    let after = new.replace("\r\n", "\n");
    let eol = if before.ends_with('\n') { "" } else { "\n" };
    let (a, b) = (format!("{before}{eol}"), format!("{after}{eol}"));
    let a: Vec<&str> = a.split_terminator('\n').collect();
    let b: Vec<&str> = b.split_terminator('\n').collect();
    if a == b {
        return Some(Vec::new());
    }
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let limit = a.len().min(b.len()) - prefix;
    let suffix = (0..limit)
        .take_while(|i| a[a.len() - 1 - i] == b[b.len() - 1 - i])
        .count();
    let (removed, added) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    if removed.len() + added.len() > budget {
        return None;
    }
    let (lead, trail) = (prefix.min(CONTEXT), suffix.min(CONTEXT));
    let context = |lines: &[&str]| lines.iter().map(|l| format!(" {l}")).collect::<Vec<_>>();
    let mut lines = context(&a[prefix - lead..prefix]);
    lines.extend(removed.iter().map(|l| format!("-{l}")));
    lines.extend(added.iter().map(|l| format!("+{l}")));
    lines.extend(context(&a[a.len() - suffix..a.len() - suffix + trail]));
    Some(vec![Hunk {
        old_start: prefix - lead + 1,
        old_lines: lead + removed.len() + trail,
        new_start: prefix - lead + 1,
        new_lines: lead + added.len() + trail,
        lines,
    }])
}

fn changed_lines(hunks: &[Hunk]) -> usize {
    hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| line.starts_with('+') || line.starts_with('-'))
        .count()
}

fn section(path: &str, hunks: &[Hunk], label: &str) -> String {
    if hunks.is_empty() {
        return String::new();
    }
    let mut out = vec![format!("--- {path}"), format!("+++ {path}")];
    for hunk in hunks {
        out.push(format!(
            "@@ -{},{} +{},{} @@{label}",
            hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
        ));
        out.extend(hunk.lines.iter().cloned());
    }
    out.join("\n") + "\n"
}

/// `StartLine` only starts the runtime's search range. Pass `read_pre_edit` only while the
/// edit is pending, when the file still holds the old text.
pub fn edit_patch(
    path: &str,
    raw_input: &Value,
    locations: &Value,
    read_pre_edit: Option<&dyn Fn(&str) -> Option<String>>,
) -> Option<EditPatch> {
    let mut chunks = chunks_of(raw_input)?;
    let announced = locations
        .as_array()
        .filter(|entries| entries.iter().all(Value::is_object))
        .and_then(|entries| line_of(entries.first()?.get("line")));
    if chunks.len() == 1 && chunks[0].start.is_none() {
        chunks[0].start = announced;
    }
    let size: usize = chunks
        .iter()
        .map(|c| c.target.chars().count() + c.replacement.chars().count())
        .sum();
    if size > EDIT_TEXT_BUDGET {
        return Some(EditPatch::Omitted);
    }
    let mut budget = EDIT_DIFF_BUDGET;
    let mut file: Option<Option<String>> = None;
    let (mut placed, mut snippets) = (Vec::new(), Vec::new());
    for chunk in &chunks {
        // Whether a changed final line break splits, joins or removes lines depends on what
        // follows the match; only a whole-line delete is certain.
        let ends_line = chunk.target.ends_with('\n');
        let uncertain = if chunk.replacement.is_empty() {
            !ends_line
        } else {
            ends_line != chunk.replacement.ends_with('\n')
        };
        if uncertain {
            return Some(EditPatch::Omitted);
        }
        let Some(hunks) = snippet_hunks(&chunk.target, &chunk.replacement, budget) else {
            return Some(EditPatch::Omitted);
        };
        // A change to the line ending alone leaves no LF hunk to show.
        if hunks.is_empty() && chunk.target != chunk.replacement {
            return Some(EditPatch::Omitted);
        }
        budget = match budget.checked_sub(changed_lines(&hunks)) {
            Some(left) => left,
            None => return Some(EditPatch::Omitted),
        };
        let start = read_pre_edit.and_then(|read| {
            let text = file.get_or_insert_with(|| read(path).map(|t| t.replace("\r\n", "\n")));
            let from = chunk.start.unwrap_or(1);
            let to = chunk.end.unwrap_or(usize::MAX);
            unique_start_line(
                text.as_deref(),
                &chunk.target.replace("\r\n", "\n"),
                from,
                to,
            )
        });
        match start {
            Some(start) => placed.push((start, hunks)),
            None => snippets.extend(hunks),
        }
    }
    // A placed hunk beside an unplaced one would still number the unplaced one from line 1.
    if !placed.is_empty() && !snippets.is_empty() {
        return Some(EditPatch::Omitted);
    }
    placed.sort_by_key(|(start, _)| *start);
    let mut shift: isize = 0;
    let mut placed_hunks = Vec::new();
    for (start, hunks) in placed {
        for mut hunk in hunks {
            let growth = hunk.new_lines as isize - hunk.old_lines as isize;
            hunk.old_start += start - 1;
            hunk.new_start = (hunk.new_start as isize + start as isize - 1 + shift) as usize;
            shift += growth;
            placed_hunks.push(hunk);
        }
    }
    let patch = [
        section(path, &placed_hunks, ""),
        section(path, &snippets, SNIPPET_LABEL),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join("\n");
    (!patch.is_empty()).then_some(EditPatch::Patch(patch))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn patch(raw_input: Value, locations: Value, file: Option<&str>) -> Option<EditPatch> {
        let read = |_: &str| file.map(str::to_owned);
        edit_patch("f.rs", &raw_input, &locations, Some(&read))
    }

    #[test]
    fn edit_chunks_are_placed_at_their_unique_match_or_labeled_snippets() {
        let file = Some("a\nc\nb\nc\nd\n");
        let one = |target: &str, replacement: &str| json!({"TargetContent": target, "ReplacementContent": replacement});
        assert_eq!(
            patch(one("b\n", "B\n"), Value::Null, file),
            Some(EditPatch::Patch(
                "--- f.rs\n+++ f.rs\n@@ -3,1 +3,1 @@\n-b\n+B\n".into()
            ))
        );
        // Two matches: unplaced, unless StartLine (snake_case here) narrows the search.
        let snippet = patch(one("c\n", "C\n"), Value::Null, file).unwrap();
        let EditPatch::Patch(text) = &snippet else {
            panic!("{snippet:?}")
        };
        assert!(is_snippet_patch(text) && text.contains("@@ -1,1 +1,1 @@ snippet, line unknown"));
        let narrowed =
            json!({"target_content": "c\n", "replacement_content": "C\n", "start_line": 3});
        assert_eq!(
            patch(narrowed, Value::Null, file),
            Some(EditPatch::Patch(
                "--- f.rs\n+++ f.rs\n@@ -4,1 +4,1 @@\n-c\n+C\n".into()
            ))
        );
        // The announced location starts a lone chunk's search the same way.
        let located = patch(one("c\n", "C\n"), json!([{"line": 3}]), file).unwrap();
        assert!(matches!(located, EditPatch::Patch(text) if text.contains("@@ -4,1 +4,1 @@\n")));

        let mixed = json!({"ReplacementChunks": [one("b\n", "B\n"), one("zz\n", "Z\n")]});
        assert_eq!(patch(mixed, Value::Null, file), Some(EditPatch::Omitted));
        let shifted = json!({"ReplacementChunks": [one("d\n", "D\n"), one("a\n", "a1\na2\n")]});
        let EditPatch::Patch(text) = patch(shifted, Value::Null, file).unwrap() else {
            panic!("both chunks place")
        };
        assert!(text.contains("@@ -1,1 +1,2 @@\n-a\n+a1\n+a2\n@@ -5,1 +6,1 @@\n-d\n+D\n"));
        // A changed final line break depends on what follows the match.
        assert_eq!(
            patch(one("b\n", "B"), Value::Null, file),
            Some(EditPatch::Omitted)
        );
        assert_eq!(patch(json!({"path": "f.rs"}), Value::Null, file), None);
    }
}
