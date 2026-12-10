// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravityEditLocation.ts

//! agy reports replacements as bare old/new snippets. Each chunk is placed at its unique match
//! in the pre-edit file; chunks that cannot all be placed are labeled as snippets.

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Same,
    Removed,
    Added,
}

/// Myers' line diff in forward order, or `None` once it needs more than `max_edits` edits.
fn diff_lines<'t>(a: &[&'t str], b: &[&'t str], max_edits: usize) -> Option<Vec<(Op, &'t str)>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let offset = (n + m + 1) as usize;
    let mut v = vec![0isize; 2 * offset + 1];
    // trace[d] holds V for diagonals -d..=d as it stood when step d began.
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let at = |k: isize| (k + offset as isize) as usize;
    let mut end = None;
    'search: for d in 0..=(n + m).min(max_edits as isize) {
        trace.push(v[at(-d)..=at(d)].to_vec());
        for k in (-d..=d).step_by(2) {
            let mut x = if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) {
                v[at(k + 1)]
            } else {
                v[at(k - 1)] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[at(k)] = x;
            if x >= n && y >= m {
                end = Some(d);
                break 'search;
            }
        }
    }
    let mut ops = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..=end?).rev() {
        let snap = &trace[d as usize];
        let old = |k: isize| snap[(k + d) as usize];
        let k = x - y;
        let (prev_x, prev_y) = if d == 0 {
            (0, 0)
        } else {
            let prev_k = if k == -d || (k != d && old(k - 1) < old(k + 1)) {
                k + 1
            } else {
                k - 1
            };
            (old(prev_k), old(prev_k) - prev_k)
        };
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push((Op::Same, a[x as usize]));
        }
        if d > 0 && x == prev_x {
            y -= 1;
            ops.push((Op::Added, b[y as usize]));
        } else if d > 0 {
            x -= 1;
            ops.push((Op::Removed, a[x as usize]));
        }
    }
    ops.reverse();
    Some(ops)
}

/// Unified-diff hunks with `CONTEXT` lines around each change; nearer changes share a hunk,
/// and each change lists its removed lines before its added ones.
fn hunks_of(ops: &[(Op, &str)]) -> Vec<Hunk> {
    let changes: Vec<usize> = (0..ops.len()).filter(|&i| ops[i].0 != Op::Same).collect();
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for &i in &changes {
        match groups.last_mut() {
            Some((_, last)) if i - *last <= 2 * CONTEXT + 1 => *last = i,
            _ => groups.push((i, i)),
        }
    }
    let count = |range: &[(Op, &str)], side: Op| {
        range
            .iter()
            .filter(|(op, _)| *op == Op::Same || *op == side)
            .count()
    };
    groups
        .into_iter()
        .map(|(first, last)| {
            let (start, stop) = (
                first.saturating_sub(CONTEXT),
                (last + CONTEXT + 1).min(ops.len()),
            );
            let span = &ops[start..stop];
            let (old_lines, new_lines) = (count(span, Op::Removed), count(span, Op::Added));
            let mut lines = Vec::new();
            let mut pending_added = Vec::new();
            for (op, line) in span {
                match op {
                    Op::Same => {
                        lines.append(&mut pending_added);
                        lines.push(format!(" {line}"));
                    }
                    Op::Removed => lines.push(format!("-{line}")),
                    Op::Added => pending_added.push(format!("+{line}")),
                }
            }
            lines.append(&mut pending_added);
            Hunk {
                // As jsdiff, an empty side starts at the line before it.
                old_start: count(&ops[..start], Op::Removed) + usize::from(old_lines > 0),
                old_lines,
                new_start: count(&ops[..start], Op::Added) + usize::from(new_lines > 0),
                new_lines,
                lines,
            }
        })
        .collect()
}

/// A target without its newline keeps the line's own newline, on both sides.
fn snippet_hunks(old: &str, new: &str, budget: usize) -> Option<Vec<Hunk>> {
    let before = old.replace("\r\n", "\n");
    let after = new.replace("\r\n", "\n");
    let eol = if before.ends_with('\n') { "" } else { "\n" };
    let (a, b) = (format!("{before}{eol}"), format!("{after}{eol}"));
    let a: Vec<&str> = a.split_terminator('\n').collect();
    let b: Vec<&str> = b.split_terminator('\n').collect();
    Some(hunks_of(&diff_lines(&a, &b, budget)?))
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

/// Reads the pre-edit file at a path; `None` leaves the edit unlocated.
pub type PreEditReader<'a> = &'a dyn Fn(&str) -> Option<String>;

/// `StartLine` only starts the runtime's search range. Pass `read_pre_edit` only while the
/// edit is pending, when the file still holds the old text.
pub fn edit_patch(
    path: &str,
    raw_input: &Value,
    locations: &Value,
    read_pre_edit: Option<PreEditReader<'_>>,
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
        let growth: isize = hunks
            .iter()
            .map(|h| h.new_lines as isize - h.old_lines as isize)
            .sum();
        for mut hunk in hunks {
            hunk.old_start += start - 1;
            hunk.new_start = (hunk.new_start as isize + start as isize - 1 + shift) as usize;
            placed_hunks.push(hunk);
        }
        shift += growth;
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
        // A whole-line delete numbers its empty side from the line before, as jsdiff does.
        assert_eq!(
            patch(one("b\n", ""), Value::Null, file),
            Some(EditPatch::Patch(
                "--- f.rs\n+++ f.rs\n@@ -3,1 +2,0 @@\n-b\n".into()
            ))
        );

        // Two edits 600 unchanged lines apart are two small hunks, not one 1,204-line change.
        let same = "same\n".repeat(600);
        let far = one(
            &format!("first\n{same}last\n"),
            &format!("FIRST\n{same}LAST\n"),
        );
        let EditPatch::Patch(text) = patch(far, Value::Null, None).unwrap() else {
            panic!("two small edits fit the budget")
        };
        let headers: Vec<_> = text.lines().filter(|line| line.starts_with("@@")).collect();
        let label = " snippet, line unknown";
        assert_eq!(
            headers,
            [
                format!("@@ -1,5 +1,5 @@{label}"),
                format!("@@ -598,5 +598,5 @@{label}")
            ]
        );
        let changed = text
            .lines()
            .filter(|l| !l.starts_with("---") && !l.starts_with("+++"));
        assert_eq!(changed.filter(|l| l.starts_with(['-', '+'])).count(), 4);
    }
}
