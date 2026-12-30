//! Whole sign-ins against a provider in this process.

use std::sync::{Arc, Mutex};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_SHA256};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as BASE64;
use contract_auth::{AuthError, CredentialRecord, HostId};
use reqwest::Url;
use serde_json::{Value, json};
use siwc::{Endpoints, Siwc, now};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

type Fields = Vec<(String, String)>;

/// Answers the requests of a sign-in. It can be told what to say.
#[derive(Clone)]
struct Provider {
    key: Arc<KeyPair>,
    url: String,
    /// The path and the form of each POST.
    posts: Arc<Mutex<Vec<(String, Fields)>>>,
    /// The nonce of the sign-in that runs, and the scopes that it gets.
    nonce: Arc<Mutex<String>>,
    scope: Arc<Mutex<&'static str>>,
    /// The status and body of the next POST, in the place of the normal one.
    says: Arc<Mutex<Option<(u16, Value)>>>,
}

const SCOPE: &str = "openid resource.invoke chatgpt.tokens.use.direct";

impl Provider {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = Self {
            key: Arc::new(KeyPair::generate(KeySize::Rsa2048).unwrap()),
            url: format!("http://{}", listener.local_addr().unwrap()),
            posts: Arc::default(),
            nonce: Arc::default(),
            scope: Arc::new(Mutex::new(SCOPE)),
            says: Arc::default(),
        };
        let server = provider.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (target, body) = read(&mut socket).await;
                let (status, answer) = server.answer(&target, &body);
                let answer = match answer {
                    Value::Null => String::new(),
                    answer => answer.to_string(),
                };
                let answer = format!(
                    "HTTP/1.1 {status} X\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                );
                socket.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        provider
    }

    fn siwc(&self, dir: &std::path::Path) -> Siwc {
        let at = |path: &str| format!("{}{path}", self.url);
        let endpoints = Endpoints {
            issuer: at(""),
            authorize: at("/authorize"),
            token: at("/token"),
            revoke: at("/revoke"),
            keys: at("/keys"),
        };
        Siwc::with_endpoints(dir.to_path_buf(), endpoints).unwrap()
    }

    fn answer(&self, target: &str, body: &str) -> (u16, Value) {
        let encode = |bytes: &[u8]| BASE64.encode(bytes);
        if target == "GET /keys" {
            let public = self.key.public_key();
            let n = encode(public.modulus().big_endian_without_leading_zero());
            let e = encode(public.exponent().big_endian_without_leading_zero());
            return (
                200,
                json!({"keys": [{"kid": "k", "kty": "RSA", "n": n, "e": e}]}),
            );
        }
        let form = Url::parse(&format!("http://x/?{body}")).unwrap();
        let form: Vec<_> = form.query_pairs().into_owned().collect();
        let client = field(&form, "client_id").unwrap_or_default();
        self.posts.lock().unwrap().push((target.into(), form));
        if let Some(answer) = self.says.lock().unwrap().take() {
            return answer;
        }
        if target == "POST /revoke" {
            return (200, Value::Null);
        }
        let claims = json!({"iss": self.url, "aud": client, "sub": "user", "email": "a@b",
            "exp": now() + 60, "nonce": *self.nonce.lock().unwrap()});
        let head = json!({"alg": "RS256", "kid": "k"}).to_string();
        let text = format!(
            "{}.{}",
            encode(head.as_bytes()),
            encode(claims.to_string().as_bytes())
        );
        let mut signature = vec![0; self.key.public_modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                text.as_bytes(),
                &mut signature,
            )
            .unwrap();
        let id = format!("{text}.{}", encode(&signature));
        let scope = *self.scope.lock().unwrap();
        (
            200,
            json!({"access_token": "a", "refresh_token": "r", "id_token": id,
                "expires_in": 3600, "earliest_refresh_at": 5, "scope": scope}),
        )
    }

    /// The part of the user: opens the page, and sends the browser back with `fields`.
    fn browser(&self, url: &str, fields: &[(&'static str, &'static str)]) -> Fields {
        let sent: Vec<_> = Url::parse(url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        *self.nonce.lock().unwrap() = field(&sent, "nonce").unwrap();
        let redirect = field(&sent, "redirect_uri").unwrap();
        let state = field(&sent, "state").unwrap();
        let mut back = Url::parse_with_params(&redirect, fields).unwrap();
        back.query_pairs_mut().append_pair("state", &state);
        tokio::spawn(async move {
            // Another program cannot end the sign-in.
            let forged = format!("{redirect}?state=wrong&error=access_denied");
            let forged = reqwest::get(forged).await.unwrap();
            assert_eq!(forged.status().as_u16(), 404);
            assert!(reqwest::get(back).await.unwrap().status().is_success());
        });
        sent
    }
}

fn field(fields: &[(String, String)], name: &str) -> Option<String> {
    let found = fields.iter().find(|(key, _)| key == name);
    found.map(|(_, value)| value.clone())
}

/// The method and path, and the body.
async fn read(socket: &mut tokio::net::TcpStream) -> (String, String) {
    let mut got = Vec::new();
    loop {
        let n = socket.read_buf(&mut got).await.unwrap();
        assert!(n > 0, "the request ended early");
        let text = String::from_utf8_lossy(&got).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = head
            .to_lowercase()
            .split_once("content-length: ")
            .map_or(0, |(_, rest)| rest.lines().next().unwrap().parse().unwrap());
        if body.len() >= length {
            let target = head.lines().next().unwrap().replace(" HTTP/1.1", "");
            return (target, body.to_string());
        }
    }
}

async fn sign_in(
    provider: &Provider,
    siwc: &Siwc,
    fields: &[(&'static str, &'static str)],
) -> (Result<CredentialRecord, AuthError>, Fields) {
    let mut sent = Vec::new();
    let open = |url: &str| sent = provider.browser(url, fields);
    let result = siwc.sign_in(HostId("the-host".into()), open).await;
    (result, sent)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_id_is_used_again() {
    let provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let siwc = provider.siwc(dir.path());
    let fields = [("code", "the-code"), ("client_id", "issued")];
    let (result, sent) = sign_in(&provider, &siwc, &fields).await;
    let record = result.unwrap();
    assert_eq!(record.client_id, "issued");
    assert_eq!(record.subject, "user");
    assert_eq!(record.host_id.0, "the-host");
    assert_eq!(record.tokens.refresh_at, Some(5));
    assert!(record.tokens.expires_at > now() + 3000);
    let get = |name| field(&sent, name);
    assert_eq!(get("client_id").unwrap(), "dynamic_agent_client");
    assert_eq!(get("agent_name_hint").unwrap(), "mh");
    assert_eq!(get("ext_agent_host_id").unwrap(), "the-host");
    assert_eq!(get("resource").unwrap(), "https://api.openai.com/v1");

    // The exchange of the code has the same address, and no host id.
    let (_, form) = provider.posts.lock().unwrap().remove(0);
    assert_eq!(field(&form, "redirect_uri"), get("redirect_uri"));
    assert_eq!(field(&form, "client_id").unwrap(), "issued");
    assert_eq!(field(&form, "ext_agent_host_id"), None);

    // The next sign-in names the client. The answer can leave it out.
    let again = provider.siwc(dir.path());
    let (result, sent) = sign_in(&provider, &again, &[("code", "c")]).await;
    assert_eq!(result.unwrap().client_id, "issued");
    assert_eq!(field(&sent, "client_id").unwrap(), "issued");
    assert_eq!(field(&sent, "agent_name_hint"), None);
    // But it cannot name another one.
    let other = [("code", "c"), ("client_id", "other")];
    let (result, _) = sign_in(&provider, &again, &other).await;
    let error = result.unwrap_err().to_string();
    assert!(error.contains("another client id"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_ins_that_fail() {
    let provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let siwc = provider.siwc(dir.path());
    for (fields, why) in [
        (vec![("error", "access_denied")], "cancelled"),
        (vec![("code", "c")], "no client id"),
        (
            vec![("code", "c"), ("client_id", "dynamic_agent_client")],
            "no client id",
        ),
        (vec![("client_id", "x")], "no code"),
        (
            vec![("code", "c"), ("client_id", "x"), ("iss", "https://evil")],
            "another issuer",
        ),
    ] {
        let error = sign_in(&provider, &siwc, &fields).await.0.unwrap_err();
        assert!(error.to_string().contains(why), "{why}: {error}");
    }
    assert!(provider.posts.lock().unwrap().is_empty());
    assert!(!dir.path().join("client-id").exists());

    // Without the plan the session is of no use, so it is revoked.
    *provider.scope.lock().unwrap() = "openid";
    let fields = [("code", "c"), ("client_id", "x")];
    let error = sign_in(&provider, &siwc, &fields).await.0.unwrap_err();
    assert!(error.to_string().contains("did not allow"), "{error}");
    let (path, form) = provider.posts.lock().unwrap().pop().unwrap();
    assert_eq!(path, "POST /revoke");
    assert_eq!(field(&form, "token").unwrap(), "r");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refresh() {
    let provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let siwc = provider.siwc(dir.path());
    let fields = [("code", "c"), ("client_id", "x")];
    let record = sign_in(&provider, &siwc, &fields).await.0.unwrap();
    provider.posts.lock().unwrap().clear();
    let says = |status, body| *provider.says.lock().unwrap() = Some((status, body));

    // What the answer leaves out stays.
    says(
        200,
        json!({"access_token": "a2", "refresh_token": "r2", "expires_in": 10}),
    );
    let tokens = siwc.refresh(&record).await.unwrap();
    assert_eq!(tokens.access.expose(), "a2");
    assert_eq!(tokens.refresh.expose(), "r2");
    assert_eq!(tokens.id, record.tokens.id);
    assert_eq!(tokens.scopes, record.tokens.scopes);
    assert_eq!(tokens.refresh_at, None);
    let (_, form) = provider.posts.lock().unwrap().remove(0);
    for (name, value) in [
        ("grant_type", "refresh_token"),
        ("refresh_token", "r"),
        ("client_id", "x"),
        ("resource", "https://api.openai.com/v1"),
    ] {
        assert_eq!(field(&form, name).as_deref(), Some(value));
    }

    says(400, json!({"error": "invalid_grant"}));
    let error = siwc.refresh(&record).await.unwrap_err();
    assert!(matches!(error, AuthError::SignInAgain(_)), "{error}");
    says(401, json!({"error": {"code": "refresh_token_reused"}}));
    let error = siwc.refresh(&record).await.unwrap_err();
    assert!(matches!(error, AuthError::SignInAgain(_)), "{error}");
    says(503, Value::Null);
    let error = siwc.refresh(&record).await.unwrap_err();
    assert!(matches!(error, AuthError::Temporary(_)), "{error}");
}
