use serde::Deserialize;
use serde::de::DeserializeOwned;
use toml::Spanned;
use toml::de::{DeTable, DeValue, ValueDeserializer};

use crate::source::{ConfigError, Sources};

/// The settings of one plugin, not yet read into its own type.
///
/// Every struct of a settings type needs `#[serde(deny_unknown_fields)]` and must not
/// use `#[serde(flatten)]`. Otherwise a mistyped field is accepted without a word.
/// [`PluginConfig::assert_no_unknown_fields`] checks that in a test.
#[derive(Clone, Debug)]
pub struct PluginConfig<'a> {
    sources: &'a Sources,
    value: Spanned<DeValue<'a>>,
}

/// The settings type of a plugin that has no settings.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoSettings {}

impl<'a> PluginConfig<'a> {
    pub(crate) fn new(sources: &'a Sources, value: Spanned<DeValue<'a>>) -> Self {
        Self { sources, value }
    }

    /// For sensitive opt-in plugins. A parsed draft is not authority to execute.
    pub fn require_local_file(&self, dir: &std::path::Path) -> Result<(), ConfigError> {
        if self.sources.trusted_local(dir) {
            Ok(())
        } else {
            Err(self.error("requires a trusted local profile in the mh config directory (owned, not linked or writable by others)"))
        }
    }

    /// Reads the settings. The error names the file and the line.
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, ConfigError> {
        T::deserialize(ValueDeserializer::from(self.value.clone())).map_err(|e| {
            let at = e.span().map_or(self.value.span().start, |span| span.start);
            self.sources.error(at, e.message())
        })
    }

    /// An error that points at the block of the plugin.
    pub fn error(&self, message: impl Into<String>) -> ConfigError {
        self.sources.error(self.value.span().start, message)
    }

    /// For the tests of a plugin: `example` must be valid settings, and `T` must refuse
    /// a key that it does not have in every table of it. So the example should have
    /// every table that the settings can have.
    ///
    /// # Panics
    ///
    /// When one of the two does not hold.
    pub fn assert_no_unknown_fields<T: DeserializeOwned>(example: &str) {
        let mut sources = Sources::default();
        let index = sources.add("example", example);
        let root = sources.parse(index).unwrap_or_else(|e| panic!("{e}"));
        let block = Spanned::new(root.span(), DeValue::Table(root.into_inner()));
        let parse = |value| PluginConfig::new(&sources, value).parse::<T>();
        if let Err(e) = parse(block.clone()) {
            panic!("the example is not valid: {e}");
        }

        let mut paths = Vec::new();
        tables(block.get_ref(), &mut Vec::new(), &mut paths);
        for path in paths {
            let mut value = block.clone();
            table_at(&mut value, &path).insert(
                Spanned::new(0..0, "zz-not-a-field".into()),
                Spanned::new(0..0, DeValue::Boolean(true)),
            );
            assert!(
                parse(value).is_err(),
                "an unknown field is accepted in the table at {path:?}"
            );
        }
    }
}

#[derive(Clone, Debug)]
enum Step {
    Key(String),
    Index(usize),
}

/// The paths of all tables in `value`.
fn tables(value: &DeValue<'_>, here: &mut Vec<Step>, out: &mut Vec<Vec<Step>>) {
    match value {
        DeValue::Table(table) => {
            out.push(here.clone());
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

fn table_at<'v, 'a>(value: &'v mut Spanned<DeValue<'a>>, path: &[Step]) -> &'v mut DeTable<'a> {
    let mut at = value;
    for step in path {
        at = match (step, at.get_mut()) {
            (Step::Key(key), DeValue::Table(table)) => table.get_mut(key.as_str()),
            (Step::Index(index), DeValue::Array(array)) => array.get_mut(*index),
            _ => None,
        }
        .expect("the path came from this value");
    }
    match at.get_mut() {
        DeValue::Table(table) => table,
        _ => unreachable!("the path ends at a table"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Strict {
        inner: HashMap<String, StrictInner>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct StrictInner {
        a: u32,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Loose {
        inner: LooseInner,
    }

    #[derive(Deserialize)]
    #[allow(dead_code)]
    struct LooseInner {
        a: u32,
    }

    #[test]
    fn the_check_accepts_a_strict_type() {
        PluginConfig::assert_no_unknown_fields::<Strict>("[inner.x]\na = 1");
    }

    #[test]
    #[should_panic(expected = "an unknown field is accepted")]
    fn the_check_finds_a_loose_struct() {
        PluginConfig::assert_no_unknown_fields::<Loose>("[inner]\na = 1");
    }
}
