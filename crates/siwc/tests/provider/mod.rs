//! A provider in this process. The tests of the window use it too.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_SHA256};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as BASE64;
use reqwest::Url;
use serde_json::{Value, json};
use siwc::{Endpoints, Siwc, now};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

pub type Fields = Vec<(String, String)>;

/// Answers the requests of a sign-in. It can be told what to say.
#[derive(Clone)]
pub struct Provider {
    pub key: Arc<KeyPair>,
    pub url: String,
    /// The path and the form of each POST.
    pub posts: Arc<Mutex<Vec<(String, Fields)>>>,
    /// The nonce of the sign-in that runs, and the scopes that it gets.
    pub nonce: Arc<Mutex<String>>,
    pub scope: Arc<Mutex<&'static str>>,
    /// The status and body of the next POST, in the place of the normal one.
    pub says: Arc<Mutex<Option<(u16, Value)>>>,
}

const SCOPE: &str = "openid resource.invoke chatgpt.tokens.use.direct";

impl Provider {
    pub async fn start() -> Self {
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

    pub fn siwc(&self, dir: &std::path::Path) -> Siwc {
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
            json!({"access_token": "the-access-token", "refresh_token": "the-refresh-token", "id_token": id,
                "expires_in": 3600, "earliest_refresh_at": 5, "scope": scope}),
        )
    }

    /// The part of the user: opens the page, and sends the browser back with `fields`.
    pub fn browser(&self, url: &str, fields: &[(&'static str, &'static str)]) -> Fields {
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

pub fn field(fields: &[(String, String)], name: &str) -> Option<String> {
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
