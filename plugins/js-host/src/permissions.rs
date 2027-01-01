//! The user sets a ceiling per directory. A plugin must also request each capability.
//! Loading a draft additionally binds its exact request to the one-time approval.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use contract_tools::{ToolFilter, is_execution_tool, is_plugin_tool};
use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::secret::Binding;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    pub network: BTreeSet<String>,
    pub secrets: BTreeSet<String>,
    pub tools: BTreeSet<String>,
    pub events: BTreeSet<String>,
    pub agents: bool,
    pub rewrite: bool,
    pub approve: bool,
}

impl Permissions {
    fn validate(&self) -> Result<(), String> {
        for origin in &self.network {
            let url = Url::parse(origin).map_err(|_| "invalid network origin")?;
            if !matches!(url.scheme(), "http" | "https")
                || url.origin().ascii_serialization() != *origin
            {
                return Err("use a canonical HTTP(S) origin without path or trailing slash".into());
            }
        }
        if self.events.iter().any(|event| {
            !matches!(
                event.as_str(),
                "tool.before" | "tool.after" | "context.build"
            )
        }) {
            return Err("unknown JS event permission".into());
        }
        if self
            .tools
            .iter()
            .any(|tool| tool.is_empty() || tool == "*" || is_plugin_tool(tool))
        {
            return Err("invalid nested tool permission".into());
        }
        Ok(())
    }

    /// Narrow the original filter, so an event handler cannot redirect a nested
    /// call to a different tool outside the grant.
    pub fn nested(&self, original: &ToolFilter) -> ToolFilter {
        ToolFilter::Only(
            self.tools
                .iter()
                .filter(|name| original.allows(name))
                .cloned()
                .collect(),
        )
    }

    pub fn allows_url(&self, url: &Url) -> bool {
        url.username().is_empty()
            && url.password().is_none()
            && matches!(url.scheme(), "http" | "https")
            && self.network.contains(&url.origin().ascii_serialization())
    }

    fn covers(&self, request: &Self) -> bool {
        request.network.is_subset(&self.network)
            && request.secrets.is_subset(&self.secrets)
            && request.tools.is_subset(&self.tools)
            && request.events.is_subset(&self.events)
            && (!request.agents || self.agents)
            && (!request.rewrite || self.rewrite)
            && (!request.approve || self.approve)
    }
}

pub struct Policy {
    pub config_dir: PathBuf,
    pub secrets: BTreeMap<String, Binding>,
    pub grants: BTreeMap<String, Permissions>,
    pub drafts: BTreeSet<String>,
}

impl Policy {
    pub fn validate(&self) -> Result<(), String> {
        for (alias, binding) in &self.secrets {
            if alias.is_empty()
                || !alias
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Err("invalid secret alias".into());
            }
            binding
                .validate()
                .map_err(|reason| format!("secret `{alias}`: {reason}"))?;
        }
        for (name, grant) in &self.grants {
            if name.is_empty() || name.starts_with('.') || name.contains('/') || name == "*" {
                return Err("invalid js-host grant name".into());
            }
            grant
                .validate()
                .map_err(|reason| format!("grant `{name}`: {reason}"))?;
            if grant
                .secrets
                .iter()
                .any(|key| !self.secrets.contains_key(key))
            {
                return Err(format!(
                    "grant `{name}` refers to an undefined secret alias"
                ));
            }
        }
        if self
            .drafts
            .iter()
            .any(|name| !self.grants.contains_key(name))
        {
            return Err("each name in drafts must have a grant".into());
        }
        Ok(())
    }

    pub fn ceiling(&self, name: &str, temporary: bool) -> Permissions {
        let mut grant = self.grants.get(name).cloned().unwrap_or_default();
        if temporary {
            if !self.drafts.contains(name) {
                return Permissions::default();
            }
            // These capabilities need a separately installed and reviewed plugin.
            grant.approve = false;
            grant.agents = false;
            grant.rewrite = false;
            grant.tools.retain(|name| !is_execution_tool(name));
        }
        grant
    }

    pub fn check(
        &self,
        dir: &str,
        name: &str,
        requested: &Permissions,
        draft: Option<&Permissions>,
    ) -> Result<(), String> {
        if let Some(approved) = draft {
            if name != dir {
                return Err(format!("manifest.name must be `{dir}`"));
            }
            if requested != approved {
                return Err(
                    "manifest.permissions must match the approved plugin_load permissions".into(),
                );
            }
        }
        if requested == &Permissions::default() {
            return Ok(());
        }
        requested.validate()?;
        if name != dir {
            return Err("a plugin requesting permissions must use its directory name".into());
        }
        if !self.ceiling(dir, draft.is_some()).covers(requested) {
            return Err(format!(
                "permission denied for `{dir}`; check the js-host profile grants and drafts list"
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_and_nested_call_filters_only_narrow_access() {
        let access = Permissions {
            network: ["https://example.invalid".into()].into(),
            tools: ["read_file".into(), "list_dir".into()].into(),
            ..Permissions::default()
        };
        access.validate().unwrap();
        let permits = |s| access.allows_url(&Url::parse(s).unwrap());
        assert!(permits("https://example.invalid:443/status"));
        for url in [
            "https://example.invalid:8443/status",
            "http://example.invalid/",
            "https://example.invalid.evil.invalid/",
            "https://user@example.invalid/",
        ] {
            assert!(!permits(url));
        }
        let filter = access.nested(&ToolFilter::Only(vec!["list_dir".into(), "shell".into()]));
        assert!(filter.allows("list_dir"));
        assert!(!filter.allows("read_file"));
        assert!(!filter.allows("shell"));
    }

    #[test]
    fn profile_grants_do_not_implicitly_authorize_drafts() {
        let grant = Permissions {
            events: ["tool.before".into()].into(),
            ..Permissions::default()
        };
        let mut policy = Policy {
            config_dir: PathBuf::new(),
            grants: [("demo".into(), grant.clone())].into(),
            secrets: BTreeMap::new(),
            drafts: BTreeSet::new(),
        };
        policy.validate().unwrap();
        assert!(policy.check("demo", "demo", &grant, None).is_ok());
        assert!(policy.check("demo", "demo", &grant, Some(&grant)).is_err());
        policy.drafts.insert("demo".into());
        assert!(policy.check("demo", "demo", &grant, Some(&grant)).is_ok());
        assert!(policy.check("copy", "demo", &grant, None).is_err());
        policy
            .grants
            .get_mut("demo")
            .unwrap()
            .secrets
            .insert("undefined".into());
        assert!(policy.validate().is_err());
    }
}
