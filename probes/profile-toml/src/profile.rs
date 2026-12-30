//! A stand-in for `mh-profile`: reads a profile, lays a user file over a
//! built-in one, and hands each plugin its own block.
//!
//! Every key and value keeps its position in the file it came from. The
//! positions of all files share one number line, so a position alone tells
//! the file.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use toml::Spanned;
use toml::de::{DeArray, DeTable, DeValue, ValueDeserializer};

pub struct Sources {
    files: Vec<SourceFile>,
}

struct SourceFile {
    name: String,
    text: String,
    /// Where this file starts on the shared number line.
    start: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Diag {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl Sources {
    pub fn new() -> Sources {
        Sources { files: Vec::new() }
    }

    pub fn add(&mut self, name: &str, text: &str) -> usize {
        let start = self.files.last().map_or(0, |f| f.start + f.text.len() + 1);
        self.files.push(SourceFile {
            name: name.into(),
            text: text.into(),
            start,
        });
        self.files.len() - 1
    }

    pub fn diag(&self, position: usize, message: impl Into<String>) -> Diag {
        let file = self
            .files
            .iter()
            .rev()
            .find(|f| f.start <= position)
            .expect("a position in some file");
        let before = &file.text[..(position - file.start).min(file.text.len())];
        Diag {
            file: file.name.clone(),
            line: before.matches('\n').count() + 1,
            column: before.len() - before.rfind('\n').map_or(0, |i| i + 1) + 1,
            message: message.into(),
        }
    }

    fn parse(&self, index: usize) -> Result<Spanned<DeTable<'_>>, Diag> {
        let file = &self.files[index];
        match DeTable::parse(&file.text) {
            Ok(table) => Ok(shift_table(table, file.start)),
            Err(e) => Err(self.diag(file.start + e.span().map_or(0, |s| s.start), e.message())),
        }
    }
}

fn shift_span(span: std::ops::Range<usize>, by: usize) -> std::ops::Range<usize> {
    span.start + by..span.end + by
}

fn shift_table<'a>(table: Spanned<DeTable<'a>>, by: usize) -> Spanned<DeTable<'a>> {
    let span = shift_span(table.span(), by);
    let mut out = DeTable::new();
    for (key, value) in table.into_inner() {
        out.insert(
            Spanned::new(shift_span(key.span(), by), key.into_inner()),
            shift_value(value, by),
        );
    }
    Spanned::new(span, out)
}

fn shift_value<'a>(value: Spanned<DeValue<'a>>, by: usize) -> Spanned<DeValue<'a>> {
    let span = shift_span(value.span(), by);
    let inner = match value.into_inner() {
        DeValue::Table(table) => {
            DeValue::Table(shift_table(Spanned::new(0..0, table), by).into_inner())
        }
        DeValue::Array(array) => {
            let mut out = DeArray::new();
            for item in array.iter().cloned() {
                out.push(shift_value(item, by));
            }
            DeValue::Array(out)
        }
        other => other,
    };
    Spanned::new(span, inner)
}

/// Lays `over` on `base`. Two tables are merged key by key. Anything else,
/// arrays too, is replaced as a whole.
fn merge<'a>(base: &mut DeTable<'a>, over: DeTable<'a>) {
    for (key, value) in over {
        let name = key.get_ref().to_string();
        match (base.remove_entry(name.as_str()), value) {
            (Some((_, old)), new) if old.get_ref().is_table() && new.get_ref().is_table() => {
                let (DeValue::Table(mut merged), span) = (old.into_inner(), new.span()) else {
                    unreachable!()
                };
                let DeValue::Table(new) = new.into_inner() else {
                    unreachable!()
                };
                merge(&mut merged, new);
                // The merged table counts as written where the user wrote theirs.
                base.insert(key, Spanned::new(span, DeValue::Table(merged)));
            }
            (_, new) => {
                base.insert(key, new);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    extends: Option<Spanned<String>>,
    plugins: Option<Spanned<Vec<Spanned<String>>>>,
    #[serde(default)]
    add: Vec<Spanned<String>>,
    #[serde(default)]
    remove: Vec<Spanned<String>>,
}

pub struct Resolved<'a> {
    sources: &'a Sources,
    /// The enabled plugins, each with the place that enabled it.
    pub plugins: Vec<Spanned<String>>,
    blocks: DeTable<'a>,
}

fn split<'a>(
    sources: &'a Sources,
    index: usize,
) -> Result<(Head, Spanned<DeValue<'a>>, DeTable<'a>), Diag> {
    let root = sources.parse(index)?;
    let whole = root.span();
    let (mut head, mut blocks) = (None, DeTable::new());
    for (key, value) in root.into_inner() {
        match key.get_ref().as_ref() {
            "profile" => head = Some(value),
            "plugin" => match value.into_inner() {
                DeValue::Table(table) => blocks = table,
                _ => return Err(sources.diag(key.span().start, "`plugin` must be a table")),
            },
            other => {
                return Err(sources.diag(
                    key.span().start,
                    format!("unknown table `{other}`, expected `profile` or `plugin`"),
                ));
            }
        }
    }
    let head_value = head.ok_or_else(|| sources.diag(whole.start, "missing table `profile`"))?;
    let head = Head::deserialize(ValueDeserializer::from(head_value.clone())).map_err(|e| {
        sources.diag(
            e.span().map_or(head_value.span().start, |s| s.start),
            e.message(),
        )
    })?;
    Ok((head, head_value, blocks))
}

pub fn resolve<'a>(
    sources: &'a Sources,
    user: usize,
    builtins: &BTreeMap<&str, usize>,
    known_plugins: &[&str],
) -> Result<Resolved<'a>, Vec<Diag>> {
    let one = |d: Diag| vec![d];
    let (head, head_value, user_blocks) = split(sources, user).map_err(one)?;
    let user_block_names: Vec<Spanned<String>> = user_blocks
        .iter()
        .map(|(k, _)| Spanned::new(k.span(), k.get_ref().to_string()))
        .collect();

    let (plugins, blocks) = match &head.extends {
        Some(extends) => {
            if let Some(plugins) = &head.plugins {
                return Err(one(sources.diag(
                    plugins.span().start,
                    "`plugins` cannot be used with `extends`, use `add` and `remove`",
                )));
            }
            let Some(&base) = builtins.get(extends.get_ref().as_str()) else {
                let names: Vec<&str> = builtins.keys().copied().collect();
                return Err(one(sources.diag(
                    extends.span().start,
                    format!(
                        "no built-in profile `{}`, expected one of {}",
                        extends.get_ref(),
                        names.join(", ")
                    ),
                )));
            };
            let (base_head, base_value, mut blocks) = split(sources, base).map_err(one)?;
            let mut plugins = base_head
                .plugins
                .ok_or_else(|| {
                    one(sources.diag(base_value.span().start, "missing field `plugins`"))
                })?
                .into_inner();
            for name in &head.remove {
                let before = plugins.len();
                plugins.retain(|p| p.get_ref() != name.get_ref());
                if plugins.len() == before {
                    return Err(one(sources.diag(
                        name.span().start,
                        format!(
                            "`{}` is not in the profile `{}`",
                            name.get_ref(),
                            extends.get_ref()
                        ),
                    )));
                }
            }
            plugins.extend(head.add.iter().cloned());
            merge(&mut blocks, user_blocks);
            (plugins, blocks)
        }
        None => {
            if let Some(extra) = head.add.first().or(head.remove.first()) {
                return Err(one(
                    sources.diag(extra.span().start, "`add` and `remove` need `extends`")
                ));
            }
            let plugins = head
                .plugins
                .ok_or_else(|| {
                    one(sources.diag(head_value.span().start, "missing field `plugins`"))
                })?
                .into_inner();
            (plugins, user_blocks)
        }
    };

    let mut diags = Vec::new();
    for plugin in &plugins {
        if !known_plugins.contains(&plugin.get_ref().as_str()) {
            diags.push(sources.diag(
                plugin.span().start,
                format!("no plugin `{}` in this build", plugin.get_ref()),
            ));
        }
    }
    // A block of the user for a plugin that is not enabled is a mistake. A
    // block of the built-in profile for a plugin the user removed is not.
    for name in &user_block_names {
        if !plugins.iter().any(|p| p.get_ref() == name.get_ref()) {
            diags.push(sources.diag(
                name.span().start,
                format!("the plugin `{}` is not enabled", name.get_ref()),
            ));
        }
    }
    if !diags.is_empty() {
        return Err(diags);
    }
    Ok(Resolved {
        sources,
        plugins,
        blocks,
    })
}

impl<'a> Resolved<'a> {
    /// What the constructor of a plugin gets.
    pub fn config(&self, plugin: &Spanned<String>) -> PluginConfig<'a> {
        let value = match self.blocks.get(plugin.get_ref().as_str()) {
            Some(block) => block.clone(),
            // No block: an empty table at the place that enabled the plugin.
            None => Spanned::new(plugin.span(), DeValue::Table(DeTable::new())),
        };
        PluginConfig {
            sources: self.sources,
            value,
        }
    }
}

pub struct PluginConfig<'a> {
    sources: &'a Sources,
    value: Spanned<DeValue<'a>>,
}

enum Step {
    Key(String),
    Index(usize),
}

impl Step {
    fn copy(&self) -> Step {
        match self {
            Step::Key(k) => Step::Key(k.clone()),
            Step::Index(i) => Step::Index(*i),
        }
    }
}

fn steps(path: &serde_ignored::Path<'_>, out: &mut Vec<Step>) {
    use serde_ignored::Path;
    match path {
        Path::Root => {}
        Path::Seq { parent, index } => {
            steps(parent, out);
            out.push(Step::Index(*index));
        }
        Path::Map { parent, key } => {
            steps(parent, out);
            out.push(Step::Key(key.clone()));
        }
        Path::Some { parent }
        | Path::NewtypeStruct { parent }
        | Path::NewtypeVariant { parent } => steps(parent, out),
    }
}

impl<'a> PluginConfig<'a> {
    /// A whole file as one block, for tests of a settings type.
    pub fn whole_file(sources: &'a Sources, index: usize) -> Result<PluginConfig<'a>, Diag> {
        let root = sources.parse(index)?;
        let span = root.span();
        Ok(PluginConfig {
            sources,
            value: Spanned::new(span, DeValue::Table(root.into_inner())),
        })
    }

    /// One copy of the block for each table in it, with a key added to that
    /// table that no settings type has.
    pub fn with_an_unknown_key_in_each_table(&self) -> Vec<(String, PluginConfig<'a>)> {
        fn tables(value: &DeValue<'_>, here: &mut Vec<Step>, out: &mut Vec<Vec<Step>>) {
            match value {
                DeValue::Table(table) => {
                    out.push(here.iter().map(Step::copy).collect());
                    for (key, child) in table {
                        here.push(Step::Key(key.get_ref().to_string()));
                        tables(child.get_ref(), here, out);
                        here.pop();
                    }
                }
                DeValue::Array(array) => {
                    for (index, child) in array.iter().enumerate() {
                        here.push(Step::Index(index));
                        tables(child.get_ref(), here, out);
                        here.pop();
                    }
                }
                _ => {}
            }
        }
        let mut paths = Vec::new();
        tables(self.value.get_ref(), &mut Vec::new(), &mut paths);
        let mut out = Vec::new();
        for path in paths {
            let mut value = self.value.clone();
            let mut at = &mut value;
            for step in &path {
                at = match (step, at.get_mut()) {
                    (Step::Key(key), DeValue::Table(table)) => {
                        table.get_mut(key.as_str()).expect("path")
                    }
                    (Step::Index(index), DeValue::Array(array)) => {
                        array.get_mut(*index).expect("path")
                    }
                    _ => unreachable!("the path came from this value"),
                };
            }
            let DeValue::Table(table) = at.get_mut() else {
                unreachable!("the path ends at a table")
            };
            table.insert(
                Spanned::new(0..0, "zz-not-a-field".into()),
                Spanned::new(0..0, DeValue::Boolean(true)),
            );
            let name: Vec<String> = path
                .iter()
                .map(|s| match s {
                    Step::Key(k) => k.clone(),
                    Step::Index(i) => format!("[{i}]"),
                })
                .collect();
            let name = if name.is_empty() {
                "the block".to_string()
            } else {
                name.join(".")
            };
            out.push((
                name,
                PluginConfig {
                    sources: self.sources,
                    value,
                },
            ));
        }
        out
    }
}

impl PluginConfig<'_> {
    fn error(&self, e: toml::de::Error) -> Diag {
        self.sources.diag(
            e.span().map_or(self.value.span().start, |s| s.start),
            e.message(),
        )
    }

    /// The type itself refuses unknown fields with `deny_unknown_fields`.
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, Vec<Diag>> {
        T::deserialize(ValueDeserializer::from(self.value.clone())).map_err(|e| vec![self.error(e)])
    }

    /// The type says nothing about unknown fields. Every key that it did not
    /// read is reported from here.
    pub fn parse_and_report_unread<T: DeserializeOwned>(&self) -> Result<T, Vec<Diag>> {
        let mut unread: Vec<Vec<Step>> = Vec::new();
        let result: Result<T, _> =
            serde_ignored::deserialize(ValueDeserializer::from(self.value.clone()), |path| {
                let mut list = Vec::new();
                steps(&path, &mut list);
                unread.push(list);
            });
        let mut diags: Vec<Diag> = unread.iter().map(|path| self.unread(path)).collect();
        match result {
            Ok(value) if diags.is_empty() => Ok(value),
            Ok(_) => Err(diags),
            Err(e) => {
                diags.push(self.error(e));
                Err(diags)
            }
        }
    }

    /// Finds the key at the end of `path` in the block.
    fn unread(&self, path: &[Step]) -> Diag {
        let mut at = &self.value;
        let mut position = at.span().start;
        let mut name = String::new();
        for step in path {
            let next = match (step, at.get_ref()) {
                (Step::Key(key), DeValue::Table(table)) => {
                    table.get_key_value(key.as_str()).map(|(k, v)| {
                        position = k.span().start;
                        name = key.clone();
                        v
                    })
                }
                (Step::Index(index), DeValue::Array(array)) => {
                    array.get(*index).inspect(|v| position = v.span().start)
                }
                _ => None,
            };
            match next {
                Some(value) => at = value,
                None => break,
            }
        }
        self.sources
            .diag(position, format!("unknown field `{name}`"))
    }
}
