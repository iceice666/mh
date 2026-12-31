use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Deserialize;
use toml::Spanned;
use toml::de::{DeTable, DeValue, ValueDeserializer};

use crate::config::PluginConfig;
use crate::source::{ConfigError, Sources, merge};

/// The profiles that a user can choose from: the built-in ones, and the files in the
/// config directory.
#[derive(Clone, Debug)]
pub struct Profiles {
    /// The name and the text of each.
    pub builtin: &'static [(&'static str, &'static str)],
    pub dir: PathBuf,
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

/// One file, cut into its two parts.
struct Parts<'a> {
    head: Head,
    /// Where the table `profile` is.
    head_at: usize,
    blocks: DeTable<'a>,
}

impl Profiles {
    /// Reads the files of a profile. The file of the user wins over the built-in
    /// profile with the same name.
    pub fn read(&self, name: &str) -> Result<Profile, ConfigError> {
        let path = self.path(name)?;
        let shown = path.display().to_string();
        match std::fs::read_to_string(&path) {
            Ok(text) => self.parse_source(shown, text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.parse_source(builtin_name(name), self.builtin_or_error(name)?)
            }
            Err(e) => Err(no_position(shown, format!("cannot read the profile: {e}"))),
        }
    }

    pub(crate) fn path(&self, name: &str) -> Result<PathBuf, ConfigError> {
        let path = self.dir.join(format!("{name}.toml"));
        if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\', '\0']) {
            return Err(no_position(
                path.display().to_string(),
                "invalid profile name".into(),
            ));
        }
        Ok(path)
    }

    pub(crate) fn builtin_or_error(&self, name: &str) -> Result<&'static str, ConfigError> {
        self.builtin(name).ok_or_else(|| {
            no_position(
                self.dir.join(format!("{name}.toml")).display().to_string(),
                format!(
                    "there is no profile `{name}`: no such file, and the built-in ones are {}",
                    self.builtin_names()
                ),
            )
        })
    }

    /// Parses the draft against the same built-in profiles as a file read at startup.
    pub fn parse(&self, name: &str, text: &str) -> Result<Profile, ConfigError> {
        self.parse_source(self.path(name)?.display().to_string(), text)
    }

    fn parse_source(&self, shown: String, text: impl Into<String>) -> Result<Profile, ConfigError> {
        let mut sources = Sources::default();
        let main = sources.add(shown, text);

        // The built-in profile below it has to be in `sources` before anything borrows
        // from there.
        let extends = split(&sources, main)?.head.extends;
        let base = match &extends {
            Some(base) => match self.builtin(base.get_ref()) {
                Some(text) => Some(sources.add(builtin_name(base.get_ref()), text)),
                None => {
                    let message = format!(
                        "there is no built-in profile `{}`, only {}",
                        base.get_ref(),
                        self.builtin_names()
                    );
                    return Err(sources.error(base.span().start, message));
                }
            },
            None => None,
        };
        Ok(Profile {
            sources,
            main,
            base,
        })
    }

    fn builtin(&self, name: &str) -> Option<&'static str> {
        self.builtin
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, text)| *text)
    }

    fn builtin_names(&self) -> String {
        let names: Vec<String> = self.builtin.iter().map(|(n, _)| format!("`{n}`")).collect();
        names.join(", ")
    }
}

fn builtin_name(name: &str) -> String {
    format!("<built-in>/{name}.toml")
}

pub(crate) fn no_position(file: String, message: String) -> ConfigError {
    ConfigError {
        file,
        line: 1,
        column: 1,
        message,
    }
}

/// The text of one profile, with the built-in one that it extends.
#[derive(Debug)]
pub struct Profile {
    sources: Sources,
    main: usize,
    base: Option<usize>,
}

/// A plugin of the profile, and its settings.
#[derive(Clone, Debug)]
pub struct Enabled<'a> {
    pub name: String,
    pub config: PluginConfig<'a>,
}

impl Profile {
    /// Effective settings of all enabled plugins, including inherited fields.
    pub fn settings(
        &self,
        known: &[&str],
    ) -> Result<BTreeMap<String, toml::Value>, Vec<ConfigError>> {
        self.plugins(known)?
            .into_iter()
            .map(|plugin| {
                plugin
                    .config
                    .parse()
                    .map(|value| (plugin.name, value))
                    .map_err(|e| vec![e])
            })
            .collect()
    }

    pub(crate) fn base_plugins(&self) -> Result<Option<Vec<String>>, ConfigError> {
        let Some(base) = self.base else {
            return Ok(None);
        };
        let list = split(&self.sources, base)?.list(&self.sources)?;
        Ok(Some(list.into_iter().map(Spanned::into_inner).collect()))
    }

    /// The plugins in the order of the profile. `known` are the plugins of this build.
    /// Every mistake in the lists is reported, not only the first.
    pub fn plugins(&self, known: &[&str]) -> Result<Vec<Enabled<'_>>, Vec<ConfigError>> {
        let sources = &self.sources;
        let mut main = split(sources, self.main).map_err(|e| vec![e])?;
        let own_blocks: Vec<(String, usize)> = main
            .blocks
            .iter()
            .map(|(key, _)| (key.get_ref().to_string(), key.span().start))
            .collect();

        let mut errors = Vec::new();
        let (list, blocks) = match self.base {
            Some(base) => {
                if let Some(plugins) = &main.head.plugins {
                    errors.push(sources.error(
                        plugins.span().start,
                        "`plugins` cannot be used with `extends`: use `add` and `remove`",
                    ));
                }
                let mut base = split(sources, base).map_err(|e| vec![e])?;
                let mut list = base.list(sources).map_err(|e| vec![e])?;
                for name in &main.head.remove {
                    let before = list.len();
                    list.retain(|plugin| plugin.get_ref() != name.get_ref());
                    if list.len() == before {
                        errors.push(sources.error(
                            name.span().start,
                            format!(
                                "`{}` is not in the profile that this extends",
                                name.get_ref()
                            ),
                        ));
                    }
                }
                list.append(&mut main.head.add);
                merge(&mut base.blocks, main.blocks);
                (list, base.blocks)
            }
            None => {
                for name in main.head.add.iter().chain(&main.head.remove) {
                    errors.push(
                        sources.error(name.span().start, "`add` and `remove` need `extends`"),
                    );
                }
                (main.list(sources).map_err(|e| vec![e])?, main.blocks)
            }
        };

        for (index, plugin) in list.iter().enumerate() {
            let name = plugin.get_ref();
            let at = plugin.span().start;
            if !known.contains(&name.as_str()) {
                errors
                    .push(sources.error(at, format!("there is no plugin `{name}` in this build")));
            }
            if list[..index].iter().any(|other| other.get_ref() == name) {
                errors.push(sources.error(at, format!("the plugin `{name}` is listed twice")));
            }
        }
        // A block of the user for a plugin that is not enabled is a mistake. A block of
        // the built-in profile for a plugin that the user removed is not.
        for (name, at) in own_blocks {
            if !list.iter().any(|plugin| *plugin.get_ref() == name) {
                errors.push(sources.error(at, format!("the plugin `{name}` is not enabled")));
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }

        let enabled = |plugin: Spanned<String>| {
            let value = match blocks.get(plugin.get_ref().as_str()) {
                Some(block) => block.clone(),
                // An empty table at the place that enabled the plugin.
                None => Spanned::new(plugin.span(), DeValue::Table(DeTable::new())),
            };
            Enabled {
                name: plugin.into_inner(),
                config: PluginConfig::new(sources, value),
            }
        };
        Ok(list.into_iter().map(enabled).collect())
    }
}

impl Parts<'_> {
    fn list(&mut self, sources: &Sources) -> Result<Vec<Spanned<String>>, ConfigError> {
        match self.head.plugins.take() {
            Some(list) => Ok(list.into_inner()),
            None => Err(sources.error(self.head_at, "missing field `plugins`")),
        }
    }
}

fn split(sources: &Sources, index: usize) -> Result<Parts<'_>, ConfigError> {
    let root = sources.parse(index)?;
    let start = root.span().start;
    let (mut head, mut blocks) = (None, DeTable::new());
    for (key, value) in root.into_inner() {
        let at = key.span().start;
        match key.get_ref().as_ref() {
            "profile" => head = Some(value),
            "plugin" => match value.into_inner() {
                DeValue::Table(table) => blocks = table,
                _ => return Err(sources.error(at, "`plugin` must be a table")),
            },
            other => {
                let message = format!("unknown field `{other}`, expected `profile` or `plugin`");
                return Err(sources.error(at, message));
            }
        }
    }
    let head = head.ok_or_else(|| sources.error(start, "missing table `profile`"))?;
    let head_at = head.span().start;
    let head = Head::deserialize(ValueDeserializer::from(head)).map_err(|e| {
        let at = e.span().map_or(head_at, |span| span.start);
        sources.error(at, e.message())
    })?;
    Ok(Parts {
        head,
        head_at,
        blocks,
    })
}
