use std::future::Future;
use std::ops::Deref;
use std::sync::Arc;

use contract_auth::{
    AccountInfo, AuthError, AuthService, CredentialRecord, Credentials, HostId, ProviderId, Secret,
    Tokens,
};
use mh_core::{Context, async_trait};
use siwc::Siwc;
use tokio::sync::{Mutex, oneshot};

use crate::store::Store;

/// A token is refreshed this long before it expires, in seconds, when the provider did
/// not name a time.
const EARLY: u64 = 300;
/// A token that is nearer to its end than this is not used, in seconds.
const LAST: u64 = 60;

pub struct Service {
    ctx: Context,
    siwc: Siwc,
    /// Held during a refresh, so that there is only one at a time.
    store: Mutex<Store>,
}

/// The Services. A request needs a task that owns the service, so this holds an `Arc`.
pub struct Handle(pub Arc<Service>);

impl Deref for Handle {
    type Target = Arc<Service>;

    fn deref(&self) -> &Arc<Service> {
        &self.0
    }
}

fn stopped() -> AuthError {
    AuthError::Internal("the plugin for the credentials stopped".to_string())
}

impl Service {
    pub fn new(ctx: Context, siwc: Siwc, store: Store) -> Self {
        Self {
            ctx,
            siwc,
            store: Mutex::new(store),
        }
    }

    /// Finishes `work` also when the caller goes away. A new refresh token that nobody
    /// writes down would end the session.
    async fn detached<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, AuthError>> + Send + 'static,
    ) -> Result<T, AuthError> {
        let (send, receive) = oneshot::channel();
        let task = async move { drop(send.send(work.await)) };
        self.ctx.spawn(task).map_err(|_| stopped())?;
        receive.await.map_err(|_| stopped())?
    }

    async fn token(self: Arc<Self>, provider: ProviderId) -> Result<Secret, AuthError> {
        let mut store = self.store.lock().await;
        let entry = store.active(&provider);
        let entry = entry.ok_or_else(|| AuthError::NotSignedIn(provider.clone()))?;
        let again = || AuthError::SignInAgain(provider.clone());
        let record = entry.record().ok_or_else(again)?;
        let now = siwc::now();
        if now < refresh_at(&record.tokens) {
            return Ok(record.tokens.access);
        }
        match self.siwc.refresh(&record).await {
            Ok(tokens) => {
                let access = tokens.access.clone();
                if let Err(error) = store.set_tokens(&provider, Some(tokens)) {
                    tracing::error!(%provider, %error, "the new tokens are only in memory");
                }
                Ok(access)
            }
            Err(error @ AuthError::SignInAgain(_)) => {
                tracing::warn!(%provider, "the sign-in is no longer valid");
                store.set_tokens(&provider, None)?;
                Err(error)
            }
            // The old one is still good for a while.
            Err(error) if now + LAST < record.tokens.expires_at => {
                tracing::warn!(%provider, %error, "goes on with the old token");
                Ok(record.tokens.access)
            }
            Err(error) => Err(error),
        }
    }

    async fn forget(self: Arc<Self>, provider: ProviderId) -> Result<(), AuthError> {
        let mut store = self.store.lock().await;
        let record = store.active(&provider).and_then(|entry| entry.record());
        let Some(record) = record else {
            return Ok(());
        };
        let revoked = self.siwc.revoke(&record).await;
        store.set_tokens(&provider, None)?;
        revoked.map_err(|error| AuthError::NotRevoked(error.to_string()))
    }
}

/// When the tokens should be refreshed.
fn refresh_at(tokens: &Tokens) -> u64 {
    let early = tokens.expires_at.saturating_sub(EARLY);
    let last = tokens.expires_at.saturating_sub(LAST);
    tokens.refresh_at.unwrap_or(early).min(last)
}

fn info(store: &Store, provider: &ProviderId) -> Option<AccountInfo> {
    let entry = store.active(provider)?;
    Some(AccountInfo {
        provider: provider.clone(),
        email: entry.email.clone(),
        signed_out: entry.tokens.is_none(),
    })
}

#[async_trait]
impl AuthService for Handle {
    async fn host_id(&self) -> Result<HostId, AuthError> {
        self.siwc.host_id()
    }

    async fn import(&self, record: CredentialRecord) -> Result<AccountInfo, AuthError> {
        if record.host_id != self.siwc.host_id()? {
            return Err(AuthError::WrongHost(record.host_id));
        }
        if record.provider.as_str() != siwc::PROVIDER {
            let message = format!("`{}` has no Sign in with ChatGPT", record.provider);
            return Err(AuthError::Refused(message));
        }
        let provider = record.provider.clone();
        let mut store = self.store.lock().await;
        store.import(record)?;
        info(&store, &provider).ok_or_else(stopped)
    }

    async fn status(&self, provider: ProviderId) -> Result<Option<AccountInfo>, AuthError> {
        Ok(info(&*self.store.lock().await, &provider))
    }

    async fn logout(&self, provider: ProviderId) -> Result<(), AuthError> {
        self.detached(self.0.clone().forget(provider)).await
    }
}

#[async_trait]
impl Credentials for Handle {
    async fn access_token(&self, provider: ProviderId) -> Result<Secret, AuthError> {
        self.detached(self.0.clone().token(provider)).await
    }

    async fn revoked(&self, provider: ProviderId, token: &Secret) {
        let mut store = self.store.lock().await;
        let tokens = store.active(&provider).and_then(|e| e.tokens.as_ref());
        if tokens.is_some_and(|tokens| tokens.access == *token) {
            tracing::warn!(%provider, "the sign-in was revoked");
            if let Err(error) = store.set_tokens(&provider, None) {
                tracing::error!(%provider, %error, "cannot delete the tokens");
            }
        }
    }
}
