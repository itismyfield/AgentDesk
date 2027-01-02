use super::surface::{COMPONENT_LIMIT, Surface, TEXT_LIMIT};
use super::table::markdown_table;
use pulldown_cmark::{Event, Options, Parser, Tag};
use serde_json::{Value, json};

impl Surface {
    pub(crate) fn tables(&self) -> Vec<Value> {
        let mut tables = Vec::new();
        let mut pending = vec!["root"];
        let mut visited = std::collections::HashSet::new();
        while let Some(id) = pending.pop() {
            if !visited.insert(id) {
                continue;
            }
            let Some(node) = self.nodes.iter().find(|node| node["id"] == id) else {
                continue;
            };
            match node["component"].as_str() {
                Some("Column" | "Card") => pending.extend(
                    node["children"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str),
                ),
                Some("Table") => {
                    if let (Ok(headers), Ok(rows)) =
                        (self.resolve(&node["headers"]), self.resolve(&node["rows"]))
                    {
                        tables.push(json!({"component":"Table", "headers":headers,"rows":rows}));
                    }
                }
                _ => {}
            }
        }
        tables
    }
}

fn cells(line: &str, width: usize) -> Option<Vec<String>> {
    let mut cells = Vec::new();
    let mut cell = String::new();
    let line = line.trim();
    let mut chars = line.strip_prefix('|').unwrap_or(line).chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '|' => {
                cells.push(cell.trim().to_owned());
                cell.clear();
            }
            '\\' if matches!(chars.peek().copied(), Some('|' | '\\')) => {
                let next = chars.next()?;
                if next == '\\' {
                    cell.push(c);
                }
                cell.push(next);
            }
            _ => cell.push(c),
        }
    }
    if !cell.is_empty() {
        cells.push(cell.trim().to_owned());
    }
    (cells.len() == width).then_some(cells)
}

fn table(source: &str, width: usize) -> Option<Value> {
    let mut lines = source.lines();
    let headers = cells(lines.next()?, width)?;
    let separators = cells(lines.next()?, width)?;
    if width < 2
        || separators.iter().any(|s| {
            let dashes = s.trim_matches(':');
            dashes.is_empty() || !dashes.bytes().all(|b| b == b'-')
        })
    {
        return None;
    }
    let rows = lines
        .map(|line| cells(line, width))
        .collect::<Option<Vec<_>>>()?;
    (!rows.is_empty()).then(|| json!({"component":"Table","headers":headers,"rows":rows}))
}

pub(crate) fn answer_blocks(text: &str, shown: &[Value]) -> String {
    let mut output = String::new();
    let mut copied = 0;
    let mut depth = 0;
    let mut tasks = false;
    let mut count = 0;
    let options = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    if text.encode_utf16().count() > TEXT_LIMIT {
        return text.to_owned();
    }
    for (event, span) in Parser::new_ext(text, options).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                depth += 1;
                if depth != 1 {
                    continue;
                }
                tasks = matches!(tag, Tag::List(None));
                if let Tag::Table(columns) = tag {
                    let source = text[span.clone()].trim_end_matches(['\n', '\r']);
                    let Some(grid) = table(source, columns.len()) else {
                        continue;
                    };
                    count += grid["rows"].as_array().map_or(0, Vec::len) + 1;
                    let end = span.start + source.len();
                    let display = if shown.contains(&grid) {
                        String::new()
                    } else {
                        let Ok(display) = markdown_table(&grid["headers"], &grid["rows"]) else {
                            continue;
                        };
                        display
                    };
                    output.push_str(&text[copied..span.start]);
                    output.push_str(&display);
                    copied = end;
                    if display.is_empty() {
                        for _ in 0..2 {
                            copied += if text[copied..].starts_with("\r\n") {
                                2
                            } else {
                                usize::from(text[copied..].starts_with('\n'))
                            };
                        }
                    }
                }
            }
            Event::End(_) => depth -= 1,
            Event::TaskListMarker(done) if tasks && depth == 2 => {
                let start = text[..span.start].rfind('\n').map_or(0, |n| n + 1);
                let prefix = &text[start..span.start];
                if !matches!(prefix.trim(), "-" | "*" | "+")
                    || text[span.end..]
                        .lines()
                        .next()
                        .is_none_or(|s| s.trim().is_empty())
                {
                    continue;
                }
                count += 1;
                output.push_str(&text[copied..span.start - prefix.trim_start().len()]);
                output.push_str(if done { "✅" } else { "⬜" });
                copied = span.end;
            }
            _ => {}
        }
    }
    output.push_str(&text[copied..]);
    if count > COMPONENT_LIMIT || output.encode_utf16().count() > TEXT_LIMIT {
        return text.to_owned();
    }
    output
}
