//! Replace a running graph without disturbing independent scopes.

use super::*;

impl Runtime {
    /// Checks a complete graph without calling `apply`. Unlike `start`, this
    /// rejects a required Service for which there is no provider.
    pub fn validate_plugins(plugins: &[Arc<dyn Plugin>]) -> Result<()> {
        Self::candidate(plugins).map(drop)
    }

    fn candidate(plugins: &[Arc<dyn Plugin>]) -> Result<Vec<Slot>> {
        let candidate = Self::new();
        for plugin in plugins {
            candidate.add(plugin.clone())?;
        }
        let mut state = lock(&candidate.inner.state);
        let providers = state.providers()?;
        state.check_cycles(&providers)?;
        for slot in &state.slots {
            for key in &slot.manifest.requires {
                if !providers.contains_key(key) {
                    return Err(Error::ServiceUnavailable(*key));
                }
            }
        }
        Ok(std::mem::take(&mut state.slots))
    }

    /// Installs a complete graph. Reuse the same Arc for unchanged plugins.
    /// Replacing a provider also restarts its consumers. Disabled names stay
    /// disabled. If apply fails, try to restore the previous graph.
    ///
    /// Once started, the transaction continues if the caller is dropped.
    /// Shutdown takes precedence and can still cancel a blocked apply.
    pub async fn reconfigure(&self, plugins: Vec<Arc<dyn Plugin>>) -> Result<()> {
        let mut next = Self::candidate(&plugins)?;
        let handle = {
            let state = lock(&self.inner.state);
            state.ensure_running()?;
            state.handle.clone().expect("running runtime has a handle")
        };
        let inner = self.inner.clone();
        handle
            .spawn(async move {
                let _graph = inner.graph.write().await;
                inner.wait_until_quiet().await;
                let previous = {
                    let state = lock(&inner.state);
                    state.ensure_running()?;
                    state.check_clean()?;
                    for slot in &mut next {
                        if let Ok(index) = state.index_of(slot.manifest.name)
                            && state.slots[index].state == PluginState::Disabled
                        {
                            slot.state = PluginState::Disabled;
                        }
                    }
                    state.slots.iter().map(Slot::snapshot).collect()
                };
                match inner.install(next).await {
                    Ok(()) => Ok(()),
                    Err(error @ (Error::ShutDown | Error::Unclean(_))) => Err(error),
                    Err(error) => {
                        inner.install(previous).await.map_err(|rollback| {
                            Error::Reconfigure(format!("{error}. Rollback failed: {rollback}"))
                        })?;
                        Err(error)
                    }
                }
            })
            .await
            .map_err(|e| Error::Reconfigure(e.to_string()))?
    }
}

impl Slot {
    /// A rollback keeps the original instances but creates new scopes for
    /// plugins stopped during the transaction.
    fn snapshot(&self) -> Self {
        Self {
            plugin: self.plugin.clone(),
            manifest: self.manifest.clone(),
            state: match self.state {
                PluginState::Active => PluginState::Pending,
                other => other,
            },
            error: self.error.clone(),
            scope: None,
            cancel_apply: None,
            after: None,
        }
    }
}

impl State {
    fn ensure_running(&self) -> Result<()> {
        match self.phase {
            Phase::Building => Err(Error::NotStarted),
            Phase::Running => Ok(()),
            Phase::ShutDown => Err(Error::ShutDown),
        }
    }

    fn check_clean(&self) -> Result<()> {
        for slot in &self.slots {
            if slot.state == PluginState::Unclean {
                return Err(Error::Unclean(slot.manifest.name.to_string()));
            }
        }
        Ok(())
    }

    /// No apply or dispose task may still be using the old slot indices.
    fn swap_slots(&mut self, mut next: Vec<Slot>) -> Vec<Slot> {
        debug_assert!(self.is_quiet());
        let mut remap = vec![None; self.slots.len()];
        for (index, slot) in next.iter_mut().enumerate() {
            if let Ok(old) = self.index_of(slot.manifest.name)
                && Arc::ptr_eq(&self.slots[old].plugin, &slot.plugin)
            {
                remap[old] = Some(index);
                std::mem::swap(slot, &mut self.slots[old]);
            }
        }
        for entry in self.services.values_mut() {
            entry.provider = remap[entry.provider].expect("live provider must be retained");
        }
        std::mem::replace(&mut self.slots, next)
    }
}

impl RuntimeInner {
    async fn install(self: &Arc<Self>, next: Vec<Slot>) -> Result<()> {
        {
            let mut state = lock(&self.state);
            state.ensure_running()?;
            // The normal stop path withdraws services and stops consumers
            // before providers. Keep the old roots disabled until the swap.
            for index in 0..state.slots.len() {
                let old = &state.slots[index];
                if !next
                    .iter()
                    .any(|slot| Arc::ptr_eq(&old.plugin, &slot.plugin))
                {
                    self.stop(&mut state, index, After::Disabled);
                }
            }
        }
        self.notify();
        self.wait_until_quiet().await;
        let retired = {
            let mut state = lock(&self.state);
            state.ensure_running()?;
            state.check_clean()?;
            let retired = state.swap_slots(next);
            self.reconcile(&mut state);
            retired
        };
        drop_guarded(retired, "retired plugins");
        self.notify();
        self.wait_until_quiet().await;
        let state = lock(&self.state);
        state.ensure_running()?;
        state.check_clean()?;
        for slot in &state.slots {
            if slot.state == PluginState::Failed {
                return Err(Error::ApplyFailed {
                    plugin: slot.manifest.name.to_string(),
                    reason: slot.error.clone().unwrap_or_default(),
                });
            }
        }
        Ok(())
    }
}
