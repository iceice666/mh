//! Providers, how a request to one is authenticated, and who keeps the credentials.
//!
//! This crate does not depend on `mh-core`, so that `crates/siwc` can use it.

use std::fmt;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// The names of the Services in the config, in JS and in RPC.
pub const AUTH_SERVICE: &str = "auth.service";
pub const CREDENTIALS: &str = "auth.credentials";

/// The name of an LLM provider, for example `openai`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProviderId(pub String);

impl ProviderId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How the requests to a provider are authenticated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthKind {
    ApiKey,
    /// Sign in with ChatGPT.
    Siwc,
}

/// A key or a token. `Debug` does not show it, but serde writes it down: a
/// [`CredentialRecord`] has to go into a file and through a connection.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret")
    }
}

/// Names a machine that keeps credentials. It is not a secret.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HostId(pub String);

impl fmt::Display for HostId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Seconds since 1970.
pub type UnixTime = u64;

/// The result of one sign-in. Only the machine `host_id` may keep it and refresh it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRecord {
    pub provider: ProviderId,
    /// The machine that the user signed in for.
    pub host_id: HostId,
    /// The client id that the provider issued. With `subject` it names the account.
    pub client_id: String,
    /// `sub` of the verified ID token.
    pub subject: String,
    #[serde(default)]
    pub email: Option<String>,
    pub signed_in_at: UnixTime,
    pub tokens: Tokens,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub access: Secret,
    /// The provider replaces it with each refresh. The old one stops working.
    pub refresh: Secret,
    pub id: Secret,
    pub expires_at: UnixTime,
    /// The provider asks for no refresh before this time.
    #[serde(default)]
    pub refresh_at: Option<UnixTime>,
    pub scopes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub provider: ProviderId,
    pub email: Option<String>,
    /// The tokens do not work any more, so the user has to sign in again.
    pub signed_out: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthError {
    #[error("nobody has signed in to `{0}`: run `mh auth login {0}`")]
    NotSignedIn(ProviderId),
    #[error("the sign-in to `{0}` is no longer valid: run `mh auth login {0}`")]
    SignInAgain(ProviderId),
    #[error("these credentials are for the machine {0}, not for this one")]
    WrongHost(HostId),
    #[error("there is a newer sign-in for this account")]
    Older,
    /// The tokens on this machine are gone, but the provider did not confirm its part.
    #[error(
        "signed out on this machine, but the provider did not confirm it ({0}): \
         disconnect mh in the settings of ChatGPT"
    )]
    NotRevoked(String),
    /// It can work the next time.
    #[error("{0}")]
    Temporary(String),
    /// The provider or the user refused.
    #[error("{0}")]
    Refused(String),
    /// The credentials could not be read or written.
    #[error("{0}")]
    Internal(String),
    /// The connection to the server failed.
    #[error("{0}")]
    Transport(String),
    /// The server does not offer this Service to remote clients.
    #[error("the server does not export `{0}`")]
    NotExported(String),
}

/// The credentials of one machine. The UI and remote clients use this. `rpc-client`
/// provides it for the credentials of the server.
#[async_trait]
pub trait AuthService: Send + Sync {
    /// The id to send when the user signs in for this machine.
    async fn host_id(&self) -> Result<HostId, AuthError>;

    /// Takes the result of a sign-in for this machine, and uses this account from now
    /// on. The same record again changes nothing, so a refreshed token is safe.
    async fn import(&self, record: CredentialRecord) -> Result<AccountInfo, AuthError>;

    /// `None` when nobody has signed in.
    async fn status(&self, provider: ProviderId) -> Result<Option<AccountInfo>, AuthError>;

    /// Revokes the session at the provider and deletes the tokens. They are deleted
    /// also when the provider does not answer, see [`AuthError::NotRevoked`].
    async fn logout(&self, provider: ProviderId) -> Result<(), AuthError>;
}

/// Gives the access token to `llm-core`. It never goes through a remote connection.
#[async_trait]
pub trait Credentials: Send + Sync {
    /// A token that has not expired. Refreshes it first when it is about to.
    async fn access_token(&self, provider: ProviderId) -> Result<Secret, AuthError>;

    /// The provider said that `token` was revoked. Deletes the tokens, unless there is
    /// a newer one by now.
    async fn revoked(&self, provider: ProviderId, token: &Secret);
}
