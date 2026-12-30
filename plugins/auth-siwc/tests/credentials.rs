//! What happens to the credentials, against a provider in this process.

use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auth_siwc::AuthSiwc;
use contract_auth::{
    AuthError, AuthService, CredentialRecord, Credentials, HostId, ProviderId, Secret, Tokens,
};
use mh_core::{Context, Manifest, Plugin, Runtime, async_trait};
use serde_json::{Value, json};
use siwc::{Endpoints, Siwc, now};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

type Both = (Arc<dyn AuthService>, Arc<dyn Credentials>);

#[derive(Clone, Default)]
struct Services(Arc<Mutex<Option<Both>>>);

#[async_trait]
impl Plugin for Services {
    fn manifest(&self) -> Manifest {
        Manifest::new("services")
            .requires::<dyn AuthService>()
            .requires::<dyn Credentials>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let services = (
            ctx.require::<dyn AuthService>()?,
            ctx.require::<dyn Credentials>()?,
        );
        *self.0.lock().unwrap() = Some(services);
        Ok(())
    }
}

/// Answers each request with the next status and body. Each answer needs a permit.
#[derive(Clone)]
struct Provider {
    url: String,
    says: Arc<Mutex<VecDeque<(u16, Value)>>>,
    /// The bodies.
    got: Arc<Mutex<Vec<String>>>,
    permits: Arc<Semaphore>,
}

impl Provider {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            says: Arc::default(),
            got: Arc::default(),
            permits: Arc::new(Semaphore::new(100)),
        };
        let server = provider.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut got = Vec::new();
                while !String::from_utf8_lossy(&got).contains("client_id=") {
                    assert!(socket.read_buf(&mut got).await.unwrap() > 0);
                }
                let got = String::from_utf8(got).unwrap();
                server.got.lock().unwrap().push(got);
                server.permits.acquire().await.unwrap().forget();
                let (status, body) = server.says.lock().unwrap().pop_front().unwrap();
                let answer = format!("HTTP/1.1 {status} X\r\nconnection: close\r\n\r\n{body}");
                socket.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        provider
    }

    fn say(&self, status: u16, body: Value) {
        self.says.lock().unwrap().push_back((status, body));
    }

    fn count(&self) -> usize {
        self.got.lock().unwrap().len()
    }
}

struct App {
    runtime: Runtime,
    auth: Arc<dyn AuthService>,
    credentials: Arc<dyn Credentials>,
}

async fn start(dir: &Path, provider: &Provider) -> App {
    let endpoints = Endpoints {
        token: format!("{}/token", provider.url),
        revoke: format!("{}/revoke", provider.url),
        ..Endpoints::default()
    };
    let siwc = Siwc::with_endpoints(dir.to_path_buf(), endpoints).unwrap();
    let services = Services::default();
    let runtime = Runtime::new();
    let plugin = AuthSiwc::new(dir.to_path_buf(), siwc);
    runtime.add(Arc::new(plugin)).unwrap();
    runtime.add(Arc::new(services.clone())).unwrap();
    runtime.start().await.unwrap();
    let (auth, credentials) = services.0.lock().unwrap().take().unwrap();
    App {
        runtime,
        auth,
        credentials,
    }
}

fn openai() -> ProviderId {
    ProviderId::new("openai")
}

/// A sign-in at the time `at`, with tokens that end in `left` seconds.
async fn record(app: &App, refresh: &str, at: u64, left: u64) -> CredentialRecord {
    CredentialRecord {
        provider: openai(),
        host_id: app.auth.host_id().await.unwrap(),
        client_id: "c".into(),
        subject: "s".into(),
        email: Some("a@b".into()),
        signed_in_at: at,
        tokens: Tokens {
            access: Secret::new(format!("access-{refresh}")),
            refresh: Secret::new(refresh),
            id: Secret::new("i"),
            expires_at: now() + left,
            refresh_at: None,
            scopes: vec![],
        },
    }
}

fn fresh(name: &str) -> Value {
    json!({"access_token": format!("access-{name}"), "refresh_token": name, "expires_in": 3600})
}

impl App {
    async fn token(&self) -> Result<String, AuthError> {
        let token = self.credentials.access_token(openai()).await;
        token.map(|token| token.expose().to_string())
    }

    /// Whether the user has to sign in again.
    async fn is_signed_out(&self) -> bool {
        let status = self.auth.status(openai()).await.unwrap();
        status.unwrap().signed_out
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import() {
    let provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let app = start(dir.path(), &provider).await;
    assert_eq!(app.token().await, Err(AuthError::NotSignedIn(openai())));
    assert_eq!(app.auth.status(openai()).await, Ok(None));

    let elsewhere = CredentialRecord {
        host_id: HostId("other".into()),
        ..record(&app, "r1", 10, 3600).await
    };
    let error = app.auth.import(elsewhere).await.unwrap_err();
    assert_eq!(error, AuthError::WrongHost(HostId("other".into())));

    // This one is refreshed at once. The same file again does not bring back the old
    // token, and neither does an older file.
    let first = record(&app, "r1", 10, 30).await;
    let info = app.auth.import(first.clone()).await.unwrap();
    assert_eq!(info.email.as_deref(), Some("a@b"));
    provider.say(200, fresh("r2"));
    assert_eq!(app.token().await.unwrap(), "access-r2");
    app.auth.import(first.clone()).await.unwrap();
    assert_eq!(app.token().await.unwrap(), "access-r2");
    let older = record(&app, "r0", 9, 3600).await;
    assert_eq!(app.auth.import(older).await, Err(AuthError::Older));

    let file = dir.path().join("credentials.json");
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // The new tokens are there after a restart, and the host is the same one.
    let host = app.auth.host_id().await;
    app.runtime.shutdown().await;
    let app = start(dir.path(), &provider).await;
    assert_eq!(app.auth.host_id().await, host);
    assert_eq!(app.token().await.unwrap(), "access-r2");
    app.auth.import(first).await.unwrap();
    assert_eq!(app.token().await.unwrap(), "access-r2");
    // A newer sign-in takes the place.
    let newer = record(&app, "r3", 11, 3600).await;
    app.auth.import(newer).await.unwrap();
    assert_eq!(app.token().await.unwrap(), "access-r3");
    assert_eq!(provider.count(), 1);
    app.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refreshes() {
    let provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let app = start(dir.path(), &provider).await;
    // There is time left, so an error does not matter yet.
    let soon = record(&app, "r1", 1, 200).await;
    app.auth.import(soon).await.unwrap();
    provider.say(503, Value::Null);
    assert_eq!(app.token().await.unwrap(), "access-r1");
    // Many at once make one request.
    provider.say(200, fresh("r2"));
    let (a, b, c) = tokio::join!(app.token(), app.token(), app.token());
    for token in [a, b, c] {
        assert_eq!(token.unwrap(), "access-r2");
    }
    assert_eq!(provider.count(), 2);

    // Without time left it does.
    let late = record(&app, "r3", 2, 30).await;
    app.auth.import(late.clone()).await.unwrap();
    provider.say(503, Value::Null);
    let error = app.token().await.unwrap_err();
    assert!(matches!(error, AuthError::Temporary(_)), "{error}");
    // The token is dead: it is deleted, and the same file does not help.
    provider.say(400, json!({"error": "invalid_grant"}));
    let again = AuthError::SignInAgain(openai());
    assert_eq!(app.token().await, Err(again.clone()));
    assert!(app.is_signed_out().await);
    assert_eq!(app.token().await, Err(again.clone()));
    assert_eq!(app.auth.import(late).await, Err(again));
    assert_eq!(provider.count(), 4);
    let file = std::fs::read_to_string(dir.path().join("credentials.json")).unwrap();
    assert!(!file.contains("r3"), "the token is still in the file");
    app.runtime.shutdown().await;
}

/// The old refresh token is used up when the provider has answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_call_does_not_lose_the_new_token() {
    let provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let app = start(dir.path(), &provider).await;
    let first = record(&app, "r1", 1, 30).await;
    app.auth.import(first).await.unwrap();
    provider.permits.forget_permits(100);
    provider.say(200, fresh("r2"));
    let call = app.credentials.access_token(openai());
    let call = tokio::time::timeout(Duration::from_millis(300), call);
    assert!(call.await.is_err());
    assert_eq!(provider.count(), 1);
    provider.permits.add_permits(1);
    assert_eq!(app.token().await.unwrap(), "access-r2");
    assert_eq!(provider.count(), 1);
    app.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_token() {
    let provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let app = start(dir.path(), &provider).await;
    let first = record(&app, "r1", 1, 3600).await;
    app.auth.import(first).await.unwrap();
    // An answer that is late does not delete a newer token.
    let old = Secret::new("access-r0");
    app.credentials.revoked(openai(), &old).await;
    assert_eq!(app.token().await.unwrap(), "access-r1");
    let current = Secret::new("access-r1");
    app.credentials.revoked(openai(), &current).await;
    assert!(app.is_signed_out().await);
    app.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_logout() {
    let provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let app = start(dir.path(), &provider).await;
    let first = record(&app, "r1", 1, 3600).await;
    app.auth.import(first).await.unwrap();
    provider.say(200, Value::Null);
    app.auth.logout(openai()).await.unwrap();
    assert!(app.is_signed_out().await);
    let sent = provider.got.lock().unwrap().remove(0);
    assert!(sent.starts_with("POST /revoke "), "{sent}");
    assert!(sent.contains("token=r1&token_type_hint=refresh_token&client_id=c"));
    // There is nothing left to revoke.
    app.auth.logout(openai()).await.unwrap();
    assert_eq!(provider.count(), 0);

    // Without an answer the tokens go away too, but the user hears of it.
    let second = record(&app, "r2", 2, 3600).await;
    app.auth.import(second).await.unwrap();
    provider.say(500, Value::Null);
    let error = app.auth.logout(openai()).await.unwrap_err();
    assert!(matches!(error, AuthError::NotRevoked(_)), "{error}");
    assert!(app.is_signed_out().await);
    app.runtime.shutdown().await;
}
