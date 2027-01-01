//! What the user chose last for a new session. It is kept in the state of the window,
//! and the conversation and the settings pages all use it.

use std::sync::Arc;

use contract_agent::{AgentId, Effort, Mode, ModelId};
use contract_ui::{ModelChoice, UiShell};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

/// The key of this plugin in the state of the window.
const STATE: &str = "chat.choice";

/// How many models the menu keeps on top.
const MAX_RECENT: usize = 5;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    /// `None` is the default model of the agent.
    pub model: Option<ModelId>,
    pub effort: Option<Effort>,
    pub mode: Mode,
    /// The models that the user chose, the newest first.
    pub recent: Vec<ModelId>,
}

/// The agent of the next new session, when a command named one. `None` is the agent
/// that every server has.
#[derive(Clone, Default)]
pub struct Pending(Arc<watch::Sender<Option<AgentId>>>);

impl Pending {
    pub fn watch(&self) -> watch::Receiver<Option<AgentId>> {
        self.0.subscribe()
    }

    pub fn set(&self, agent: Option<AgentId>) {
        self.0.send_replace(agent);
    }
}

impl Choice {
    /// Chooses a model, and puts it on top of the recent ones.
    pub fn use_model(&mut self, model: Option<ModelId>) {
        if let Some(model) = &model {
            self.recent.retain(|other| other != model);
            self.recent.insert(0, model.clone());
            self.recent.truncate(MAX_RECENT);
        }
        self.model = model;
    }
}

#[derive(Clone)]
pub struct Choices {
    now: Arc<watch::Sender<Choice>>,
    shell: Arc<dyn UiShell>,
}

impl Choices {
    pub fn load(shell: Arc<dyn UiShell>) -> Self {
        let choices = Self {
            now: Arc::default(),
            shell,
        };
        choices.load_again();
        choices
    }

    /// The window shows another server: what was kept for it takes the place of what
    /// is here.
    pub fn load_again(&self) {
        let kept = self.shell.state(STATE);
        let kept = kept.and_then(|kept| serde_json::from_value(kept).ok());
        self.now.send_replace(kept.unwrap_or_default());
        self.tell();
    }

    /// Tells the other plugins of the window about the model.
    fn tell(&self) {
        let now = self.get();
        self.shell.set_model(ModelChoice {
            model: now.model.map(|model| model.to_string()),
            effort: now.effort.map(|effort| effort.0),
        });
    }

    /// Takes the model that another plugin chooses, like the page of the settings.
    pub async fn follow(self) {
        let mut wanted = self.shell.model();
        while wanted.changed().await.is_ok() {
            let ModelChoice { model, effort, .. } = wanted.borrow_and_update().clone();
            let model = model.and_then(|model| model.parse().ok());
            let effort = effort.map(Effort);
            let now = self.get();
            if (&now.model, &now.effort) != (&model, &effort) {
                self.change(|choice| {
                    choice.use_model(model);
                    choice.effort = effort;
                });
            }
        }
    }

    pub fn get(&self) -> Choice {
        self.now.borrow().clone()
    }

    pub fn watch(&self) -> watch::Receiver<Choice> {
        self.now.subscribe()
    }

    pub fn change(&self, change: impl FnOnce(&mut Choice)) {
        let mut choice = self.get();
        change(&mut choice);
        if let Ok(kept) = serde_json::to_value(&choice) {
            self.shell.set_state(STATE, kept);
        }
        self.now.send_replace(choice);
        self.tell();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_models_of_the_last_times_are_on_top() {
        let mut choice = Choice::default();
        let model = |name: &str| -> ModelId { format!("p/{name}").parse().unwrap() };
        for name in ["a", "b", "a", "c", "d", "e", "f"] {
            choice.use_model(Some(model(name)));
        }
        let recent: Vec<String> = choice.recent.iter().map(|m| m.model.clone()).collect();
        assert_eq!(recent, ["f", "e", "d", "c", "a"]);
        choice.use_model(None);
        assert_eq!((choice.model, choice.recent.len()), (None, 5));
    }
}
