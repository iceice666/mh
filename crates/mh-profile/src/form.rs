use toml_edit::{Array, DocumentMut, Item, Table, TableLike, value};

use crate::profile::no_position;
use crate::{ConfigError, Profile, Profiles};

/// The subset of the effective profile that has dedicated controls in the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Form {
    pub plugins: Vec<String>,
    pub providers: Vec<String>,
    pub default_model: String,
    pub small_model: String,
}

impl Profiles {
    pub fn form(&self, name: &str, text: &str, known: &[&str]) -> Result<Form, Vec<ConfigError>> {
        let profile = self.parse(name, text).map_err(|e| vec![e])?;
        Form::read(&profile, known)
    }

    /// Apply just the changed fields to the local file. Inherited values should
    /// continue to follow the built-in profile after an upgrade.
    pub fn edit(
        &self,
        name: &str,
        text: &str,
        known: &[&str],
        form: &Form,
    ) -> Result<String, Vec<ConfigError>> {
        let profile = self.parse(name, text).map_err(|e| vec![e])?;
        let old = Form::read(&profile, known)?;
        if old == *form {
            return Ok(text.to_owned());
        }
        let error = |message: &str| {
            vec![no_position(
                self.dir.join(format!("{name}.toml")).display().to_string(),
                message.into(),
            )]
        };
        let mut doc = text
            .parse::<DocumentMut>()
            .map_err(|e| error(e.message()))?;
        if old.plugins != form.plugins {
            let head = doc["profile"]
                .as_table_like_mut()
                .ok_or_else(|| error("expected a profile table"))?;
            if let Some(base) = profile.base_plugins().map_err(|e| vec![e])? {
                let add = form.plugins.iter().filter(|p| !base.contains(p));
                let remove = base.iter().filter(|p| !form.plugins.contains(p));
                set_list(head, "add", add, true);
                set_list(head, "remove", remove, true);
            } else {
                set_list(head, "plugins", form.plugins.iter(), false);
            }
            if let Some(blocks) = doc.get_mut("plugin").and_then(Item::as_table_like_mut) {
                for disabled in old.plugins.iter().filter(|p| !form.plugins.contains(p)) {
                    blocks.remove(disabled);
                }
            }
        }
        if form.enabled("llm-core")
            && (old.providers != form.providers || old.default_model != form.default_model)
        {
            let llm = block(&mut doc, "llm-core")
                .ok_or_else(|| error("expected a table for llm-core"))?;
            if old.providers != form.providers {
                set_list(llm, "providers", form.providers.iter(), false);
            }
            if old.default_model != form.default_model {
                set_model(llm, "default_model", &form.default_model);
            }
        }
        if form.enabled("agent-default") && old.small_model != form.small_model {
            let agent = block(&mut doc, "agent-default")
                .ok_or_else(|| error("expected a table for agent-default"))?;
            set_model(agent, "small_model", &form.small_model);
        }
        let text = doc.to_string();
        self.form(name, &text, known)?;
        Ok(text)
    }
}

impl Form {
    fn read(profile: &Profile, known: &[&str]) -> Result<Self, Vec<ConfigError>> {
        let mut form = Self::default();
        for plugin in profile.plugins(known)? {
            match plugin.name.as_str() {
                "llm-core" => {
                    let settings: Llm = plugin.config.parse().map_err(|e| vec![e])?;
                    form.providers = settings.providers;
                    form.default_model = settings.default_model;
                }
                "agent-default" => {
                    let settings: Agent = plugin.config.parse().map_err(|e| vec![e])?;
                    form.small_model = settings.small_model;
                }
                _ => {}
            }
            form.plugins.push(plugin.name);
        }
        Ok(form)
    }

    fn enabled(&self, name: &str) -> bool {
        self.plugins.iter().any(|p| p == name)
    }
}

// Project only the fields shown in the form. The host validates all settings.
#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct Llm {
    providers: Vec<String>,
    default_model: String,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct Agent {
    small_model: String,
}

fn block<'a>(doc: &'a mut DocumentMut, name: &str) -> Option<&'a mut dyn TableLike> {
    let blocks = doc
        .entry("plugin")
        .or_insert_with(|| {
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_like_mut()?;
    blocks
        .entry(name)
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
}

fn set_list<'a>(
    table: &mut dyn TableLike,
    key: &str,
    names: impl Iterator<Item = &'a String>,
    optional: bool,
) {
    let array = names.map(String::as_str).collect::<Array>();
    if optional && array.is_empty() {
        table.remove(key);
    } else {
        set_value(table, key, value(array));
    }
}

fn set_model(table: &mut dyn TableLike, key: &str, model: &str) {
    if model.trim().is_empty() {
        table.remove(key);
    } else {
        set_value(table, key, value(model.trim()));
    }
}

/// Keep key formatting and any trailing comment when replacing a value.
fn set_value(table: &mut dyn TableLike, key: &str, mut new: Item) {
    if let Some(old) = table.get_mut(key) {
        if let (Some(before), Some(after)) = (old.as_value(), new.as_value_mut()) {
            *after.decor_mut() = before.decor().clone();
        }
        *old = new;
    } else {
        table.insert(key, new);
    }
}
