use std::collections::BTreeMap;

type Row = Vec<Option<String>>;

#[derive(Clone)]
struct Sequence {
    name: &'static str,
    columns: Vec<&'static str>,
    rows: Vec<Row>,
}

#[derive(Clone, Default)]
pub(in crate::services::discord) struct Bindings {
    fields: BTreeMap<&'static str, Option<String>>,
    sequence: Option<Sequence>,
}

impl Bindings {
    pub fn value(mut self, name: &'static str, value: Option<String>) -> Self {
        self.fields.insert(name, value);
        self
    }

    pub fn flag(self, name: &'static str, enabled: bool) -> Self {
        self.value(name, enabled.then(|| "true".to_owned()))
    }

    pub fn rows<const N: usize>(
        mut self,
        name: &'static str,
        columns: [&'static str; N],
        rows: impl Iterator<Item = [Option<String>; N]>,
    ) -> Self {
        self.sequence = Some(Sequence {
            name,
            columns: columns.into(),
            rows: rows.map(Vec::from).collect(),
        });
        self
    }

    pub(super) fn lookup<'a>(
        &'a self,
        name: &str,
        row: Option<&'a [Option<String>]>,
    ) -> Option<Option<&'a str>> {
        if let Some(value) = self.fields.get(name) {
            return Some(value.as_deref());
        }
        let sequence = self.sequence.as_ref()?;
        let row = row?;
        let index = sequence.columns.iter().position(|column| *column == name)?;
        Some(row.get(index).and_then(Option::as_deref))
    }
}

#[derive(Clone, Copy)]
struct Tag<'a> {
    offset: usize,
    name: &'a str,
}

enum Node<'a> {
    Text(&'a str),
    Value(Tag<'a>),
    Include(Tag<'a>),
    Block {
        tag: Tag<'a>,
        each: bool,
        body: Vec<Node<'a>>,
        otherwise: Vec<Node<'a>>,
    },
}

struct Parser<'a> {
    source: &'a str,
    offset: usize,
}

impl<'a> Parser<'a> {
    fn parse(
        &mut self,
        end: &str,
        allow_else: bool,
        depth: usize,
    ) -> Result<(Vec<Node<'a>>, bool), Tag<'a>> {
        let mut nodes = Vec::new();
        let error = |offset| Tag {
            offset,
            name: "syntax",
        };
        if depth > 32 {
            return Err(error(self.offset));
        }
        while let Some(start) = self.source[self.offset..].find("{{") {
            let offset = self.offset + start;
            nodes.push(Node::Text(&self.source[self.offset..offset]));
            let rest = &self.source[offset + 2..];
            let (raw, _) = rest.split_once("}}").ok_or_else(|| error(offset))?;
            self.offset = offset + raw.len() + 4;
            let raw = raw.trim();
            if !end.is_empty() && raw == end {
                return Ok((nodes, false));
            }
            if allow_else && raw == "else" {
                return Ok((nodes, true));
            }
            let (op, name) = if let Some(name) = raw.strip_prefix('>') {
                (">", name.trim())
            } else if let Some((op, name)) = raw.split_once(' ') {
                (op, name.trim())
            } else {
                ("", raw)
            };
            if name.is_empty()
                || name == "else"
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
                || name.starts_with('.')
                || name.ends_with('.')
                || name.contains("..")
                || (op != ">" && name.contains('-'))
            {
                return Err(error(offset));
            }
            let tag = Tag { offset, name };
            let node = match op {
                "" => Node::Value(tag),
                ">" => Node::Include(tag),
                "#if" | "#each" => {
                    let each = op == "#each";
                    let close = if each { "/each" } else { "/if" };
                    let (body, has_else) = self.parse(close, true, depth + 1)?;
                    let otherwise = if has_else {
                        self.parse(close, false, depth + 1)?.0
                    } else {
                        Vec::new()
                    };
                    Node::Block {
                        tag,
                        each,
                        body,
                        otherwise,
                    }
                }
                _ => return Err(error(offset)),
            };
            nodes.push(node);
        }
        if !end.is_empty() {
            return Err(error(self.offset));
        }
        nodes.push(Node::Text(&self.source[self.offset..]));
        Ok((nodes, false))
    }
}

struct Render<'a> {
    values: &'a Bindings,
    include: &'a mut dyn FnMut(&str) -> Option<String>,
    output: String,
}

impl Render<'_> {
    fn write<'a>(
        &mut self,
        nodes: &[Node<'a>],
        row: Option<&[Option<String>]>,
        active: bool,
    ) -> Result<(), Tag<'a>> {
        for node in nodes {
            match node {
                Node::Text(text) => {
                    if active {
                        self.output.push_str(text);
                    }
                }
                Node::Value(tag) => {
                    let value = self.values.lookup(tag.name, row).ok_or(*tag)?;
                    if active {
                        self.output.push_str(value.ok_or(*tag)?);
                    }
                }
                Node::Include(tag) => {
                    let text = (self.include)(tag.name).ok_or(*tag)?;
                    if active {
                        self.output.push_str(&text);
                    }
                }
                Node::Block {
                    tag,
                    each: false,
                    body,
                    otherwise,
                } => {
                    let enabled = self.values.lookup(tag.name, row).ok_or(*tag)?.is_some();
                    self.write(body, row, active && enabled)?;
                    self.write(otherwise, row, active && !enabled)?;
                }
                Node::Block {
                    tag,
                    each: true,
                    body,
                    otherwise,
                } => {
                    let values = self.values;
                    let sequence = values
                        .sequence
                        .as_ref()
                        .filter(|sequence| row.is_none() && sequence.name == tag.name)
                        .ok_or(*tag)?;
                    if !active || sequence.rows.is_empty() {
                        self.write(body, Some(&[]), false)?;
                    } else {
                        for item in &sequence.rows {
                            self.write(body, Some(item), true)?;
                        }
                    }
                    self.write(otherwise, row, active && sequence.rows.is_empty())?;
                }
            }
        }
        Ok(())
    }
}

pub(super) fn render(
    template: &'static str,
    source: &str,
    values: &Bindings,
    include: &mut dyn FnMut(&str) -> Option<String>,
) -> Option<String> {
    let mut state = Render {
        values,
        include,
        output: String::new(),
    };
    let mut parser = Parser { source, offset: 0 };
    match parser
        .parse("", false, 0)
        .and_then(|(nodes, _)| state.write(&nodes, None, true))
    {
        Ok(()) => Some(state.output),
        Err(tag) => {
            tracing::warn!(
                template,
                offset = tag.offset,
                binding = tag.name,
                "invalid registered template; omitting section"
            );
            None
        }
    }
}
