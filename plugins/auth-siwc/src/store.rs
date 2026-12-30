//! The file with the credentials.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Context as _;
use contract_auth::{AuthError, CredentialRecord, HostId, ProviderId, Secret, Tokens, UnixTime};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// One account: a client id and a user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    client_id: String,
    subject: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    provider: ProviderId,
    key: Key,
    host_id: HostId,
    pub email: Option<String>,
    signed_in_at: UnixTime,
    /// The hash of the refresh token that came with the import. The token itself is
    /// replaced with the first refresh, but the same record can come again.
    imported: String,
    /// `None` after they stopped working, or after a sign-out.
    pub tokens: Option<Tokens>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Content {
    entries: Vec<Entry>,
    /// Which account a provider uses.
    active: BTreeMap<ProviderId, Key>,
}

pub struct Store {
    path: PathBuf,
    content: Content,
}

fn hash(token: &Secret) -> String {
    format!("{:x}", Sha256::digest(token.expose()))
}

impl Entry {
    /// What a refresh or a revocation needs. `None` without tokens.
    pub fn record(&self) -> Option<CredentialRecord> {
        Some(CredentialRecord {
            provider: self.provider.clone(),
            host_id: self.host_id.clone(),
            client_id: self.key.client_id.clone(),
            subject: self.key.subject.clone(),
            email: self.email.clone(),
            signed_in_at: self.signed_in_at,
            tokens: self.tokens.clone()?,
        })
    }
}

impl Store {
    pub fn open(path: PathBuf) -> anyhow::Result<Self> {
        let content = match std::fs::read(&path) {
            // The error of serde does not go further: it could quote a token.
            Ok(bytes) => serde_json::from_slice(&bytes)
                .ok()
                .with_context(|| format!("the file {} is not valid", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Content::default(),
            Err(e) => {
                return Err(e).with_context(|| format!("cannot read {}", path.display()));
            }
        };
        Ok(Self { path, content })
    }

    fn save(&self) -> Result<(), AuthError> {
        let text = serde_json::to_string(&self.content);
        let text = text.map_err(|e| AuthError::Internal(e.to_string()))?;
        siwc::write_private(&self.path, &text).map_err(|e| {
            let path = self.path.display();
            AuthError::Internal(format!("cannot write {path}: {e}"))
        })
    }

    pub fn active(&self, provider: &ProviderId) -> Option<&Entry> {
        let key = self.content.active.get(provider)?;
        let mut entries = self.content.entries.iter();
        entries.find(|entry| entry.provider == *provider && entry.key == *key)
    }

    /// Takes a new sign-in, and makes its account the active one.
    pub fn import(&mut self, record: CredentialRecord) -> Result<(), AuthError> {
        let key = Key {
            client_id: record.client_id,
            subject: record.subject,
        };
        let new = Entry {
            provider: record.provider.clone(),
            key: key.clone(),
            host_id: record.host_id,
            email: record.email,
            signed_in_at: record.signed_in_at,
            imported: hash(&record.tokens.refresh),
            tokens: Some(record.tokens),
        };
        let mut content = self.content.clone();
        let is_same = |entry: &&mut Entry| entry.provider == new.provider && entry.key == key;
        match content.entries.iter_mut().find(is_same) {
            Some(old) if old.imported == new.imported => {
                if old.tokens.is_none() {
                    // The tokens in the record are the ones that stopped working.
                    return Err(AuthError::SignInAgain(record.provider));
                }
            }
            Some(old) if old.signed_in_at > new.signed_in_at => return Err(AuthError::Older),
            Some(old) => *old = new,
            None => content.entries.push(new),
        }
        content.active.insert(record.provider, key);
        let old = std::mem::replace(&mut self.content, content);
        self.save().inspect_err(|_| self.content = old)
    }

    /// Replaces the tokens of the active account. They count also when the file cannot
    /// be written: the ones in the file do not work any more.
    pub fn set_tokens(
        &mut self,
        provider: &ProviderId,
        tokens: Option<Tokens>,
    ) -> Result<(), AuthError> {
        let Some(key) = self.content.active.get(provider) else {
            return Ok(());
        };
        let mut entries = self.content.entries.iter_mut();
        if let Some(entry) = entries.find(|e| e.provider == *provider && e.key == *key) {
            entry.tokens = tokens;
        }
        self.save()
    }
}
