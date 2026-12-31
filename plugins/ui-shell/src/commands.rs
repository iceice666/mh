use std::collections::BTreeMap;

use contract_ui::{Action, Command, Contribution, ContributionId, DataContribution, StatusItem};
use gpui::Keystroke;
pub use ui_native_api::look::keys;

/// Where the plugin of a contribution runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Window,
    Agent,
}

/// The commands and status items of both sides.
#[derive(Default)]
pub struct Contributions {
    window: Vec<Contribution>,
    agent: Vec<Contribution>,
    shortcuts: Vec<Shortcut>,
    /// The keys that the user chose, by the name of the command. An empty text takes
    /// the shortcut away.
    chosen: BTreeMap<String, String>,
}

struct Shortcut {
    keys: Keystroke,
    side: Side,
    id: ContributionId,
    action: Action,
}

fn command(contribution: &Contribution) -> Option<&Command> {
    match &contribution.item {
        DataContribution::Command(command) => Some(command),
        DataContribution::StatusItem(_) | DataContribution::Panel(_) => None,
    }
}

impl Contributions {
    pub fn add(&mut self, new: Contribution) {
        self.window.push(new);
        self.window
            .sort_by(|a, b| (&a.plugin, &a.id).cmp(&(&b.plugin, &b.id)));
        self.find_shortcuts();
    }

    pub fn remove(&mut self, id: &ContributionId) {
        self.window.retain(|c| c.id != *id);
        self.find_shortcuts();
    }

    /// `all` is sorted by the plugin.
    pub fn set_agent(&mut self, all: Vec<Contribution>) {
        let commands = |all: &[Contribution]| -> Vec<Command> {
            all.iter().filter_map(command).cloned().collect()
        };
        let is_new = commands(&all) != commands(&self.agent)
            || !all
                .iter()
                .map(|c| &c.id)
                .eq(self.agent.iter().map(|c| &c.id));
        self.agent = all;
        // Not for every change of a status item, because it can write warnings.
        if is_new {
            self.find_shortcuts();
        }
    }

    /// The commands of the window first, so that they win.
    pub fn all(&self) -> impl Iterator<Item = (Side, &Contribution)> {
        let window = self.window.iter().map(|c| (Side::Window, c));
        window.chain(self.agent.iter().map(|c| (Side::Agent, c)))
    }

    pub fn commands(&self) -> impl Iterator<Item = (Side, &ContributionId, &Command)> {
        self.all()
            .filter_map(|(side, c)| command(c).map(|command| (side, &c.id, command)))
    }

    /// The commands, in the order of the list, for a plugin of the window that shows
    /// them too, like the list after a `/` in the input of a conversation.
    pub fn command_list(&self) -> Vec<Contribution> {
        self.all()
            .filter(|(_, c)| command(c).is_some())
            .map(|(_, c)| c.clone())
            .collect()
    }

    pub fn status_items(&self) -> impl Iterator<Item = (Side, &ContributionId, &StatusItem)> {
        self.all().filter_map(|(side, c)| match &c.item {
            DataContribution::StatusItem(item) => Some((side, &c.id, item)),
            DataContribution::Command(_) | DataContribution::Panel(_) => None,
        })
    }

    /// The settings of the user changed.
    pub fn set_keys(&mut self, chosen: BTreeMap<String, String>) {
        if self.chosen != chosen {
            self.chosen = chosen;
            self.find_shortcuts();
        }
    }

    /// What the user chose for this command. `Some("")` is no shortcut.
    fn chosen(&self, command: &Command) -> Option<&str> {
        let name = command.name.as_ref()?;
        self.chosen.get(name).map(String::as_str)
    }

    /// The shortcut of a command as a text: what the user chose, or else its own.
    pub fn shortcut_of<'a>(&'a self, command: &'a Command) -> Option<&'a str> {
        let text = self.chosen(command).or(command.shortcut.as_deref());
        text.filter(|text| !text.is_empty())
    }

    pub fn keys_of(&self, command: &Command) -> Option<Keystroke> {
        self.shortcut_of(command).and_then(keys)
    }

    /// The named command that really has these keys, for one that wanted them too.
    pub fn owner_of(&self, wanted: &Keystroke) -> Option<&Command> {
        let owner = self.shortcuts.iter().find(|s| is_same(&s.keys, wanted))?;
        let mut all = self.all();
        all.find_map(|(_, c)| command(c).filter(|_| c.id == owner.id))
    }

    pub fn has_keys(&self, id: &ContributionId) -> bool {
        self.shortcuts.iter().any(|shortcut| shortcut.id == *id)
    }

    fn find_shortcuts(&mut self) {
        let mut shortcuts: Vec<Shortcut> = Vec::new();
        // What the user chose comes first, so that it wins.
        for is_chosen in [true, false] {
            for (side, contribution) in self.all() {
                let Some(command) = command(contribution) else {
                    continue;
                };
                if self.chosen(command).is_some() != is_chosen {
                    continue;
                }
                let Some(text) = self.shortcut_of(command) else {
                    continue;
                };
                let plugin = &contribution.plugin;
                let Some(keys) = keys(text) else {
                    tracing::warn!(plugin, shortcut = text, "this is not a shortcut");
                    continue;
                };
                let is_used = |other: &Shortcut| is_same(&other.keys, &keys);
                if is_reserved(&keys) || shortcuts.iter().any(is_used) {
                    tracing::warn!(plugin, shortcut = text, "the shortcut is already used");
                    continue;
                }
                shortcuts.push(Shortcut {
                    keys,
                    side,
                    id: contribution.id.clone(),
                    action: command.action.clone(),
                });
            }
        }
        self.shortcuts = shortcuts;
    }

    pub fn for_keys(&self, typed: &Keystroke) -> Option<(Side, ContributionId, Action)> {
        let mut shortcuts = self.shortcuts.iter();
        let found = shortcuts.find(|shortcut| is_same(&shortcut.keys, typed))?;
        Some((found.side, found.id.clone(), found.action.clone()))
    }
}

/// Opens the list of the commands.
pub const COMMANDS: &str = "secondary-shift-p";
pub const QUIT: &str = "secondary-q";

/// The keys as the settings file has them, like `secondary-shift-l`.
pub fn text(keys: &Keystroke) -> String {
    let m = &keys.modifiers;
    // `secondary` is the platform key on macOS and Ctrl on the others.
    let (secondary, control) = match cfg!(target_os = "macos") {
        true => (m.platform, m.control),
        false => (m.control, false),
    };
    let platform = !cfg!(target_os = "macos") && m.platform;
    let parts = [
        (secondary, "secondary"),
        (control, "ctrl"),
        (m.alt, "alt"),
        (m.shift, "shift"),
        (platform, "super"),
    ];
    let mut text: Vec<&str> = parts.iter().filter(|p| p.0).map(|p| p.1).collect();
    text.push(&keys.key);
    text.join("-")
}

pub fn is_same(a: &Keystroke, b: &Keystroke) -> bool {
    a.modifiers == b.modifiers && a.key == b.key
}

pub fn is(typed: &Keystroke, text: &str) -> bool {
    keys(text).is_some_and(|keys| is_same(&keys, typed))
}

fn is_reserved(keys: &Keystroke) -> bool {
    is(keys, COMMANDS) || is(keys, QUIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_shortcut(plugin: &str, id: &str, shortcut: &str) -> Contribution {
        Contribution {
            id: ContributionId(id.into()),
            plugin: plugin.into(),
            item: DataContribution::Command(Command {
                name: Some(id.into()),
                title: id.into(),
                shortcut: Some(shortcut.into()),
                action: Action::new(id),
            }),
        }
    }

    #[test]
    fn one_shortcut_has_one_command() {
        let mut all = Contributions::default();
        let winner = |all: &Contributions, text: &str| {
            let found = all.for_keys(&keys(text).unwrap());
            found.map(|(side, id, _)| (side, id.0))
        };
        all.set_agent(vec![with_shortcut("a", "agent", "secondary-k")]);
        assert_eq!(
            winner(&all, "secondary-k"),
            Some((Side::Agent, "agent".into()))
        );
        // The order of the names counts, not the order of the start.
        all.add(with_shortcut("z", "last", "secondary-k"));
        all.add(with_shortcut("m", "first", "secondary-k"));
        assert_eq!(
            winner(&all, "secondary-k"),
            Some((Side::Window, "first".into()))
        );
        all.remove(&ContributionId("first".into()));
        all.remove(&ContributionId("last".into()));
        assert_eq!(
            winner(&all, "secondary-k"),
            Some((Side::Agent, "agent".into()))
        );
        // The window keeps its own, and nonsense is ignored.
        all.add(with_shortcut("b", "greedy", COMMANDS));
        all.add(with_shortcut("b", "broken", ""));
        assert_eq!(winner(&all, COMMANDS), None);
        assert_eq!(all.commands().count(), 3);
    }

    #[test]
    fn the_user_chooses_the_keys() {
        let mut all = Contributions::default();
        let winner = |all: &Contributions, text: &str| {
            let found = all.for_keys(&keys(text).unwrap());
            found.map(|(_, id, _)| id.0)
        };
        all.add(with_shortcut("a", "first", "secondary-k"));
        all.add(with_shortcut("b", "second", "secondary-l"));
        let chosen = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            let pairs = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
            pairs.collect()
        };
        // What the user chose wins over the keys that a command came with.
        all.set_keys(chosen(&[("second", "secondary-k")]));
        assert_eq!(winner(&all, "secondary-k"), Some("second".into()));
        assert_eq!(winner(&all, "secondary-l"), None);
        let first = all.commands().next().unwrap().2.clone();
        let owner = all.owner_of(&keys("secondary-k").unwrap()).unwrap();
        assert_eq!(owner.title, "second");
        assert_eq!(all.shortcut_of(&first), Some("secondary-k"));
        // An empty text takes the shortcut away.
        all.set_keys(chosen(&[("second", "")]));
        assert_eq!(winner(&all, "secondary-k"), Some("first".into()));
        assert_eq!(winner(&all, "secondary-l"), None);
        all.set_keys(BTreeMap::new());
        assert_eq!(winner(&all, "secondary-l"), Some("second".into()));

        // The text of the keys is read back as the same keys.
        for shortcut in [
            "secondary-shift-l",
            "secondary-alt-b",
            "alt-j",
            "secondary-,",
        ] {
            let parsed = keys(shortcut).unwrap();
            assert_eq!(text(&parsed), shortcut);
        }
    }
}
