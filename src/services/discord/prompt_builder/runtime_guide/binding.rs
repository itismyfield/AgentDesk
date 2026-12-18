use std::collections::BTreeMap;

use handlebars::template::{Parameter, TemplateElement};
use handlebars::{
    Context, Handlebars, Helper, HelperDef, Path, PathSeg, RenderContext, RenderError, RenderErrorReason,
    ScopedJson, Template, no_escape,
};
use serde_json::{Map, Value};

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

const MAX_BLOCK_DEPTH: usize = 32;
const RENDER_VALUE: &str = "registered_value";

type Location = (usize, usize);
type Invalid = (Location, String);

fn permitted_name(name: &str, partial: bool) -> bool {
    !name.is_empty()
        && name != "else"
        && name.len() <= 64
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.') || partial && c == b'-')
}

fn binding_path(prefix: &str, name: &str) -> Parameter {
    let name = format!("{prefix}{name}");
    let path = format!("[{name}]");
    Parameter::Path(Path::Relative((vec![PathSeg::Named(name)], path)))
}

impl Bindings {
    fn knows(&self, name: &str, row: bool) -> bool {
        self.fields.contains_key(name)
            || row
                && self
                    .sequence
                    .as_ref()
                    .is_some_and(|sequence| sequence.columns.contains(&name))
    }

    fn context<'a>(
        &'a self,
        row: Option<&'a [Option<String>]>,
        literals: &mut Vec<&'a str>,
    ) -> Map<String, Value> {
        let columns = self
            .sequence
            .as_ref()
            .filter(|_| row.is_some())
            .into_iter()
            .flat_map(|sequence| sequence.columns.iter());
        let mut context = Map::new();
        for &name in self.fields.keys().chain(columns) {
            let value = self.lookup(name, row).flatten();
            context.insert(format!("present:{name}"), Value::Bool(value.is_some()));
            if let Some(value) = value {
                context.insert(format!("value:{name}"), Value::from(literals.len()));
                literals.push(value);
            }
        }
        context
    }

    fn root_context<'a>(&'a self, literals: &mut Vec<&'a str>) -> Value {
        let mut context = self.context(None, literals);
        if let Some(sequence) = &self.sequence {
            let rows = sequence
                .rows
                .iter()
                .map(|row| Value::Object(self.context(Some(row), literals)))
                .collect();
            context.insert("rows".to_owned(), Value::Array(rows));
        }
        Value::Object(context)
    }
}

struct LiteralValues<'a>(Vec<&'a str>);

impl HelperDef for LiteralValues<'_> {
    fn call_inner<'reg: 'rc, 'rc>(
        &self,
        helper: &Helper<'rc>,
        _: &'reg Handlebars<'reg>,
        _: &'rc Context,
        _: &mut RenderContext<'reg, 'rc>,
    ) -> Result<ScopedJson<'rc>, RenderError> {
        let arg = helper
            .param(0)
            .ok_or(RenderErrorReason::ParamNotFoundForIndex(RENDER_VALUE, 0))?;
        let value = arg
            .value()
            .as_u64()
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| self.0.get(index));
        match value {
            Some(value) => Ok(ScopedJson::Derived(Value::String((*value).to_owned()))),
            None => Err(RenderErrorReason::MissingVariable(arg.relative_path().cloned()).into()),
        }
    }
}

fn keep_line_prefix(line: &str) -> bool {
    line.trim_start_matches([' ', '\t']).starts_with("{{")
}

fn protect_literal_text(source: &str, marker: &str) -> String {
    let mut protected = String::with_capacity(source.len());
    let escape = format!("\\{marker}{{{{");
    for line in source.split_inclusive('\n') {
        if keep_line_prefix(line) {
            protected.push_str(marker);
        }
        if line.contains("\\{{") {
            protected.push_str(&line.replace("\\{{", &escape));
        } else {
            protected.push_str(line);
        }
    }
    protected
}

fn source_location(
    source: &str,
    protected: &str,
    marker: &str,
    (line, column): Location,
) -> (usize, usize) {
    let Some(index) = line.checked_sub(1) else {
        return (0, 0);
    };
    let Some(preceding) = protected.lines().nth(index) else {
        return (source.len(), column);
    };
    let count = column.saturating_sub(1);
    let end = preceding.char_indices().nth(count).map_or(preceding.len(), |(i, _)| i);
    let preceding = preceding[..end].replace(marker, "");
    let line_start: usize = source.split_inclusive('\n').take(index).map(str::len).sum();
    (line_start + preceding.len(), preceding.chars().count() + 1)
}

fn validate(
    template: &mut Template,
    values: &Bindings,
    include: &mut dyn FnMut(&str) -> Option<String>,
    marker: &str,
    row: bool,
    depth: usize,
) -> Result<(), Invalid> {
    for (element, location) in template.elements.iter_mut().zip(&template.mapping) {
        let invalid = |name: &str| ((location.0, location.1), name.to_owned());
        match element {
            TemplateElement::RawString(text) => {
                if text.contains(marker) {
                    *text = text.replace(marker, "");
                }
            }
            TemplateElement::Expression(expression)
                if expression.params.is_empty()
                    && expression.hash.is_empty()
                    && expression.block_param.is_none() =>
            {
                let name = expression
                    .name
                    .as_name()
                    .filter(|name| permitted_name(name, false))
                    .ok_or_else(|| invalid("syntax"))?;
                if !values.knows(name, row) {
                    return Err(invalid(name));
                }
                let path = binding_path("value:", name);
                expression.name = Parameter::Name(RENDER_VALUE.to_owned());
                expression.params.push(path);
            }
            TemplateElement::HelperBlock(block)
                if block.params.len() == 1
                    && block.hash.is_empty()
                    && block.block_param.is_none()
                    && !block.chain =>
            {
                if depth >= MAX_BLOCK_DEPTH {
                    return Err(invalid("depth"));
                }
                let name = block.params[0]
                    .as_name()
                    .filter(|name| permitted_name(name, false))
                    .ok_or_else(|| invalid("syntax"))?;
                let each = match block.name.as_name() {
                    Some("if") if values.knows(name, row) => {
                        block.params[0] = binding_path("present:", name);
                        false
                    }
                    Some("each")
                        if !row
                            && values
                                .sequence
                                .as_ref()
                                .is_some_and(|sequence| sequence.name == name) =>
                    {
                        block.params[0] = binding_path("", "rows");
                        true
                    }
                    Some("if" | "each") => return Err(invalid(name)),
                    _ => return Err(invalid("syntax")),
                };
                if let Some(body) = &mut block.template {
                    validate(body, values, include, marker, row || each, depth + 1)?;
                }
                if let Some(otherwise) = &mut block.inverse {
                    validate(otherwise, values, include, marker, row, depth + 1)?;
                }
            }
            TemplateElement::PartialExpression(partial)
                if partial.params.is_empty() && partial.hash.is_empty() =>
            {
                let name = partial
                    .name
                    .as_name()
                    .filter(|name| permitted_name(name, true))
                    .ok_or_else(|| invalid("syntax"))?;
                *element = TemplateElement::RawString(include(name).ok_or_else(|| invalid(name))?);
            }
            _ => return Err(invalid("syntax")),
        }
    }
    Ok(())
}

fn protect(source: &str) -> (String, String) {
    let mut marker = String::from("\u{e000}");
    while source.contains(marker.as_str()) {
        marker.push('\u{e000}');
    }
    let protected = protect_literal_text(source, &marker);
    (marker, protected)
}

pub(super) fn complete_fragment(source: &str) -> bool {
    Template::compile(&protect(source).1).is_ok()
}

pub(super) fn render(
    template: &'static str,
    source: &str,
    values: &Bindings,
    include: &mut dyn FnMut(&str) -> Option<String>,
) -> Option<String> {
    let (marker, protected) = protect(source);
    let result = if let Some(offset) = protected.find("{{{{") {
        let preceding = &protected[..offset];
        let line = preceding.bytes().filter(|byte| *byte == b'\n').count() + 1;
        let column = preceding.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        Err(((line, column), "syntax".to_owned()))
    } else {
        Template::compile(&protected).map_err(|error| (error.pos().unwrap_or((0, 0)), "syntax".to_owned()))
    }
        .and_then(|mut compiled| {
            validate(&mut compiled, values, include, &marker, false, 0)?;
            let mut literals = Vec::new();
            let context = values.root_context(&mut literals);
            let mut registry = Handlebars::new();
            registry.register_escape_fn(no_escape);
            registry.set_strict_mode(true);
            registry.register_helper(RENDER_VALUE, Box::new(LiteralValues(literals)));
            registry.register_template(template, compiled);
            registry
                .render(template, &context)
                .map_err(|error| {
                    let binding = match error.reason() {
                        RenderErrorReason::MissingVariable(Some(path)) => path
                            .strip_prefix("[value:")
                            .or_else(|| path.strip_prefix("value:"))
                            .map(|name| name.trim_end_matches(']'))
                            .filter(|name| permitted_name(name, false))
                            .unwrap_or("missing value"),
                        _ => "render",
                    };
                    (
                        (error.line_no.unwrap_or(0), error.column_no.unwrap_or(0)),
                        binding.to_owned(),
                    )
                })
        });
    match result {
        Ok(text) => Some(text),
        Err(((line, column), binding)) => {
            let (offset, column) = source_location(source, &protected, &marker, (line, column));
            tracing::warn!(
                template,
                offset,
                line,
                column,
                binding,
                "invalid registered template; omitting section"
            );
            None
        }
    }
}
