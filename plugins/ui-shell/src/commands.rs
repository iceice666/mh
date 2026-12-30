use contract_ui::{Action, Command, Contribution, ContributionId, DataContribution, StatusItem};
use gpui::{Keystroke, OperatingSystem};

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
        DataContribution::StatusItem(_) => None,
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
    fn all(&self) -> impl Iterator<Item = (Side, &Contribution)> {
        let window = self.window.iter().map(|c| (Side::Window, c));
        window.chain(self.agent.iter().map(|c| (Side::Agent, c)))
    }

    pub fn commands(&self) -> impl Iterator<Item = (Side, &ContributionId, &Command)> {
        self.all()
            .filter_map(|(side, c)| command(c).map(|command| (side, &c.id, command)))
    }

    pub fn status_items(&self) -> impl Iterator<Item = (Side, &ContributionId, &StatusItem)> {
        self.all().filter_map(|(side, c)| match &c.item {
            DataContribution::StatusItem(item) => Some((side, &c.id, item)),
            DataContribution::Command(_) => None,
        })
    }

    fn find_shortcuts(&mut self) {
        let mut shortcuts: Vec<Shortcut> = Vec::new();
        for (side, contribution) in self.all() {
            let Some(command) = command(contribution) else {
                continue;
            };
            let Some(text) = &command.shortcut else {
                continue;
            };
            let plugin = &contribution.plugin;
            let Some(keys) = keys(text) else {
                tracing::warn!(plugin, shortcut = text, "this is not a shortcut");
                continue;
            };
            if is_reserved(&keys) || shortcuts.iter().any(|other| is_same(&other.keys, &keys)) {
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

pub fn keys(text: &str) -> Option<Keystroke> {
    let os = match cfg!(target_os = "macos") {
        true => OperatingSystem::Mac,
        false => OperatingSystem::Linux,
    };
    Keystroke::parse_with_os(text, os).ok()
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
}
