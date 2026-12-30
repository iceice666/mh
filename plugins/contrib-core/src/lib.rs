//! Collects the commands and status items of the plugins next to the agent, for every
//! window that is connected.

use std::collections::BTreeMap;
use std::sync::Arc;

use contract_ui::{
    Action, Contribution, ContributionId, DataContribution, OnAction, UiError, UiFeed,
    UiFeedStream, UiRegistry,
};
use futures_util::{StreamExt as _, stream};
use mh_core::{Context, Manifest, Plugin, async_trait};
use tokio::sync::watch;
use uuid::Uuid;

pub struct ContribCore;

#[async_trait]
impl Plugin for ContribCore {
    fn manifest(&self) -> Manifest {
        Manifest::new("contrib-core")
            .provides::<dyn UiRegistry>()
            .provides::<dyn UiFeed>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let registry = Arc::new(Registry::default());
        let ending = registry.clone();
        // Ends the subscriptions. They can live longer than the plugins that made them.
        ctx.effect(async move { drop(ending.entries.send_replace(None)) })?;
        ctx.provide::<dyn UiRegistry>(registry.clone())?;
        ctx.provide::<dyn UiFeed>(registry)?;
        Ok(())
    }
}

#[derive(Clone)]
struct Entry {
    contribution: Contribution,
    on_action: OnAction,
}

/// Sorted by the plugin and then by the time of [`UiRegistry::add`].
type Entries = BTreeMap<(String, ContributionId), Entry>;

struct Registry {
    /// `None` after the end.
    entries: watch::Sender<Option<Entries>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            entries: watch::Sender::new(Some(Entries::new())),
        }
    }
}

fn remove(entries: &watch::Sender<Option<Entries>>, id: &ContributionId) {
    entries.send_if_modified(|entries| {
        let Some(entries) = entries else { return false };
        let before = entries.len();
        entries.retain(|(_, other), _| other != id);
        entries.len() != before
    });
}

/// The name of the plugin, also for a child scope of it.
fn plugin(ctx: &Context) -> String {
    let name = ctx.path().split('/').next();
    name.unwrap_or_default().to_string()
}

impl UiRegistry for Registry {
    fn add(
        &self,
        ctx: &Context,
        item: DataContribution,
        on_action: OnAction,
    ) -> mh_core::Result<ContributionId> {
        // A counter would begin again after a restart. Then a client could invoke
        // another command than the one that it shows.
        let id = ContributionId(Uuid::now_v7().to_string());
        let plugin = plugin(ctx);
        let entry = Entry {
            contribution: Contribution {
                id: id.clone(),
                plugin: plugin.clone(),
                item,
            },
            on_action,
        };
        self.entries.send_modify(|entries| {
            if let Some(entries) = entries {
                entries.insert((plugin, id.clone()), entry);
            }
        });
        let (entries, ending) = (self.entries.clone(), id.clone());
        let undo = async move { remove(&entries, &ending) };
        ctx.effect(undo)
            .inspect_err(|_| remove(&self.entries, &id))?;
        Ok(id)
    }

    fn update(&self, id: &ContributionId, item: DataContribution) -> Result<(), UiError> {
        let mut is_known = false;
        self.entries.send_if_modified(|entries| {
            let mut entries = entries.iter_mut().flatten();
            let Some((_, entry)) = entries.find(|((_, other), _)| other == id) else {
                return false;
            };
            is_known = true;
            let is_new = entry.contribution.item != item;
            entry.contribution.item = item;
            is_new
        });
        is_known.then_some(()).ok_or(UiError::NotFound)
    }

    fn remove(&self, id: &ContributionId) {
        remove(&self.entries, id);
    }
}

#[async_trait]
impl UiFeed for Registry {
    async fn subscribe(&self) -> Result<UiFeedStream, UiError> {
        let mut entries = self.entries.subscribe();
        entries.mark_changed();
        let next = |mut entries: watch::Receiver<Option<Entries>>| async move {
            entries.changed().await.ok()?;
            let all = entries.borrow_and_update().as_ref().map(|entries| {
                let all = entries.values().map(|entry| entry.contribution.clone());
                all.collect::<Vec<_>>()
            })?;
            Some((all, entries))
        };
        Ok(stream::unfold(entries, next).boxed())
    }

    async fn invoke(&self, id: ContributionId, action: Action) -> Result<Option<String>, UiError> {
        let on_action = {
            let entries = self.entries.borrow();
            let mut entries = entries.iter().flatten();
            let entry = entries.find(|((_, other), _)| *other == id);
            entry.ok_or(UiError::NotFound)?.1.on_action.clone()
        };
        match on_action.call(action).await {
            Ok(result) => result.map_err(UiError::Failed),
            Err(_) => Err(UiError::Stopped),
        }
    }
}
