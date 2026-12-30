//! Sign in with ChatGPT, by the documentation of OpenAI:
//! <https://developers.openai.com/siwc/token-sharing-open-source>.
//!
//! This is the sign-in in the browser, the refresh and the revocation. Who keeps the
//! tokens is the job of `auth-siwc`. What the real servers do is in
//! `plans/milestones.md`, "SIWC 的結果".
//!
//! No token, code or URL of a sign-in may go into an error or a log.

mod browser;
mod callback;
mod files;
mod token;

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_lc_rs::{digest, rand};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as BASE64;
use contract_auth::{AuthError, CredentialRecord, HostId, ProviderId, Secret, Tokens, UnixTime};
use reqwest::Url;
use serde_json::Value;
use tokio::net::TcpListener;

use crate::browser::Browser;

pub use crate::browser::deliver;
pub use crate::files::write_private;

/// The only provider with this kind of sign-in.
pub const PROVIDER: &str = "openai";
/// What the tokens are for.
const RESOURCE: &str = "https://api.openai.com/v1";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// Without this scope, the token cannot use the plan of the user.
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
/// The client id of the first sign-in, which registers this installation.
const NEW_CLIENT: &str = "dynamic_agent_client";
const NAME: &str = "mh";

/// How long the user can take in the browser.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// The errors of a refresh after which the token never works again.
const DEAD: [&str; 6] = [
    "invalid_grant",
    "invalid_refresh_token",
    "token_expired",
    "refresh_token_expired",
    "refresh_token_invalidated",
    "refresh_token_reused",
];

/// The addresses of the provider. Only tests use others.
#[derive(Clone, Debug)]
pub struct Endpoints {
    pub issuer: String,
    pub authorize: String,
    pub token: String,
    pub revoke: String,
    pub keys: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        let at = |path: &str| format!("https://auth.openai.com{path}");
        Self {
            issuer: at(""),
            authorize: at("/api/accounts/authorize"),
            token: at("/api/accounts/oauth/token"),
            revoke: at("/api/accounts/oauth/revoke"),
            keys: at("/.well-known/jwks.json"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Siwc {
    dir: PathBuf,
    endpoints: Endpoints,
    http: reqwest::Client,
    browser: Browser,
}

pub fn now() -> UnixTime {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_secs()
}

fn internal(error: impl std::fmt::Display) -> AuthError {
    AuthError::Internal(error.to_string())
}

fn refused(message: impl Into<String>) -> AuthError {
    AuthError::Refused(message.into())
}

fn random<const N: usize>() -> Result<String, AuthError> {
    let mut bytes = [0; N];
    rand::fill(&mut bytes).map_err(|_| internal("there are no random numbers"))?;
    Ok(BASE64.encode(bytes))
}

/// The PKCE challenge for a verifier.
fn challenge(verifier: &str) -> String {
    BASE64.encode(digest::digest(&digest::SHA256, verifier.as_bytes()))
}

impl Siwc {
    /// `dir` is the data directory of mh. It gets the host id and the client id.
    pub fn new(dir: PathBuf) -> Result<Self, AuthError> {
        Self::with_endpoints(dir, Endpoints::default())
    }

    pub fn with_endpoints(dir: PathBuf, endpoints: Endpoints) -> Result<Self, AuthError> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(REQUEST_TIMEOUT)
            // The tokens would go to the other server.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("mh/", env!("CARGO_PKG_VERSION")))
            .build();
        Ok(Self {
            dir,
            endpoints,
            http: http.map_err(internal)?,
            browser: Browser::default(),
        })
    }

    /// Shows the page of a sign-in with `open` and not in the browser. For tests.
    pub fn with_browser<F>(mut self, open: impl Fn(String) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = std::io::Result<()>> + Send + 'static,
    {
        self.browser = Browser::new(open);
        self
    }

    /// The id of this machine. It is made when it is first needed.
    pub fn host_id(&self) -> Result<HostId, AuthError> {
        let new = || format!("urn:uuid:{}", uuid::Uuid::new_v4());
        let path = self.dir.join("host-id");
        files::read_or_create(&path, new).map(HostId).map_err(|e| {
            let path = path.display();
            internal(format!("cannot read or write {path}: {e}"))
        })
    }

    /// Signs the user in for the machine `host`. `open` shows the URL to the user, in the
    /// browser. The page there sends the answer to a port of this machine.
    pub async fn sign_in(
        &self,
        host: HostId,
        open: impl FnOnce(&str),
    ) -> Result<CredentialRecord, AuthError> {
        let client_file = self.dir.join("client-id");
        let known = files::read(&client_file).map_err(internal)?;
        let sent = known.clone().unwrap_or_else(|| NEW_CLIENT.to_string());
        let (state, nonce) = (random::<32>()?, random::<32>()?);
        let verifier = random::<48>()?;
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(internal)?;
        let port = listener.local_addr().map_err(internal)?.port();
        // Not `localhost`: only this address is allowed.
        let redirect = format!("http://127.0.0.1:{port}/auth/callback");

        let mut query = vec![
            ("client_id", sent.as_str()),
            ("ext_agent_host_id", &host.0),
            ("response_type", "code"),
            ("redirect_uri", &redirect),
            ("scope", SCOPE),
            ("resource", RESOURCE),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge_method", "S256"),
        ];
        let challenge = challenge(&verifier);
        query.push(("code_challenge", &challenge));
        if known.is_none() {
            query.push(("agent_name_hint", NAME));
        }
        let url = Url::parse_with_params(&self.endpoints.authorize, &query).map_err(internal)?;
        open(url.as_str());

        let answer = callback::wait(&listener, &state);
        let answer = tokio::time::timeout(SIGN_IN_TIMEOUT, answer).await;
        let answer = answer
            .map_err(|_| refused("there was no answer from the browser within 5 minutes"))?
            .map_err(internal)?;
        let get = |name: &str| {
            let field = answer.iter().find(|(key, _)| key == name);
            field.map(|(_, value)| value.as_str())
        };
        match get("error") {
            Some("access_denied") => return Err(refused("the sign-in was cancelled")),
            Some(error) => return Err(refused(format!("the sign-in failed: {error}"))),
            None => {}
        }
        if get("iss").is_some_and(|issuer| issuer != self.endpoints.issuer) {
            return Err(refused("the answer comes from another issuer"));
        }
        let client_id = match (known.is_none(), get("client_id")) {
            (true, Some(id)) if id != NEW_CLIENT && !id.is_empty() => id.to_string(),
            (true, _) => return Err(refused("the sign-in gave no client id")),
            (false, Some(id)) if id != sent => {
                return Err(refused("the answer is for another client id"));
            }
            (false, _) => sent.clone(),
        };
        let code = get("code").ok_or_else(|| refused("the answer has no code"))?;

        let body = self
            .post(
                &self.endpoints.token,
                &[
                    ("grant_type", "authorization_code"),
                    ("client_id", &client_id),
                    ("code", code),
                    ("code_verifier", &verifier),
                    ("redirect_uri", &redirect),
                    ("resource", RESOURCE),
                ],
            )
            .await
            .map_err(|failure| failure.into_error("the sign-in failed"))?;
        let tokens = tokens(&body, None)?;
        let keys = self.keys().await?;
        let claims = token::verify(
            tokens.id.expose(),
            &keys,
            &self.endpoints.issuer,
            &client_id,
            &nonce,
        )
        .map_err(|why| refused(format!("the ID token is not valid: {why}")))?;
        let subject = claims["sub"].as_str().filter(|sub| !sub.is_empty());
        let subject = subject.ok_or_else(|| refused("the ID token names no account"))?;
        if known.is_none() {
            // Another process can have registered at the same time. Its id stays, and
            // this record has its own.
            files::read_or_create(&client_file, || client_id.clone()).map_err(internal)?;
        }
        let record = CredentialRecord {
            provider: ProviderId::new(PROVIDER),
            host_id: host,
            client_id,
            subject: subject.to_string(),
            email: claims["email"].as_str().map(str::to_string),
            signed_in_at: now(),
            tokens,
        };
        if !record.tokens.scopes.iter().any(|scope| scope == PLAN_SCOPE) {
            // Nobody will use this session.
            let _ = self.revoke(&record).await;
            return Err(refused(
                "the account did not allow mh to use the ChatGPT plan",
            ));
        }
        Ok(record)
    }

    /// Gets new tokens. The old refresh token does not work any more after this, so the
    /// caller must not be cancelled before it has stored the new ones.
    pub async fn refresh(&self, record: &CredentialRecord) -> Result<Tokens, AuthError> {
        let body = self
            .post(
                &self.endpoints.token,
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", &record.client_id),
                    ("refresh_token", record.tokens.refresh.expose()),
                    ("resource", RESOURCE),
                ],
            )
            .await
            .map_err(|failure| match &failure {
                Failure::Answer { code, .. } if DEAD.contains(&code.as_str()) => {
                    AuthError::SignInAgain(record.provider.clone())
                }
                _ => failure.into_error("cannot refresh the sign-in"),
            })?;
        tokens(&body, Some(&record.tokens))
    }

    /// Ends the session at the provider. Its tokens stop working at once.
    pub async fn revoke(&self, record: &CredentialRecord) -> Result<(), AuthError> {
        let fields = [
            ("token", record.tokens.refresh.expose()),
            ("token_type_hint", "refresh_token"),
            ("client_id", &record.client_id),
        ];
        let result = self.post(&self.endpoints.revoke, &fields).await;
        result
            .map(drop)
            .map_err(|failure| failure.into_error("cannot revoke the session"))
    }

    /// The body of a success. It can be empty.
    async fn post(&self, url: &str, fields: &[(&str, &str)]) -> Result<Value, Failure> {
        let lost = |e: reqwest::Error| Failure::Lost(e.without_url().to_string());
        let response = self.http.post(url).form(fields).send().await;
        let response = response.map_err(lost)?;
        let status = response.status();
        let text = response.text().await.map_err(lost)?;
        let body: Value = serde_json::from_str(&text).unwrap_or_default();
        if status.is_success() {
            return Ok(body);
        }
        // Only the code: the rest of the body could name the account.
        let code = body["error"]["code"].as_str().or(body["error"].as_str());
        Err(Failure::Answer {
            status: status.as_u16(),
            code: code.unwrap_or("no code").to_string(),
        })
    }

    async fn keys(&self) -> Result<Value, AuthError> {
        let read = async {
            let response = self.http.get(&self.endpoints.keys).send().await?;
            response.error_for_status()?.json::<Value>().await
        };
        read.await.map_err(|e| {
            let error = e.without_url();
            AuthError::Temporary(format!("cannot read the keys of the provider: {error}"))
        })
    }
}

/// Why a request got no tokens.
enum Failure {
    Lost(String),
    Answer { status: u16, code: String },
}

impl Failure {
    fn into_error(self, what: &str) -> AuthError {
        match self {
            Self::Lost(error) => AuthError::Temporary(format!("{what}: {error}")),
            Self::Answer { status, code } => {
                let message = format!("{what}: {status} {code}");
                match status {
                    408 | 429 | 500.. => AuthError::Temporary(message),
                    _ => AuthError::Refused(message),
                }
            }
        }
    }
}

/// Reads an answer with tokens. A refresh can leave out what did not change.
fn tokens(body: &Value, old: Option<&Tokens>) -> Result<Tokens, AuthError> {
    let missing = |name: &str| refused(format!("the provider sent no `{name}`"));
    let secret = |name: &str, old: Option<&Secret>| {
        let new = body[name].as_str().filter(|text| !text.is_empty());
        new.map(Secret::new)
            .or_else(|| old.cloned())
            .ok_or_else(|| missing(name))
    };
    let scopes = match (body["scope"].as_str(), old) {
        (Some(scopes), _) => scopes.split_whitespace().map(str::to_string).collect(),
        (None, Some(old)) => old.scopes.clone(),
        (None, None) => return Err(missing("scope")),
    };
    let lifetime = body["expires_in"].as_u64();
    Ok(Tokens {
        access: secret("access_token", None)?,
        refresh: secret("refresh_token", old.map(|old| &old.refresh))?,
        id: secret("id_token", old.map(|old| &old.id))?,
        expires_at: now() + lifetime.ok_or_else(|| missing("expires_in"))?,
        refresh_at: body["earliest_refresh_at"].as_u64(),
        scopes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_is_the_one_of_rfc_7636() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
