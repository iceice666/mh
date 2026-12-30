//! Probe before step 2b: Sign in with ChatGPT for this machine and for another
//! host, with one issued client id.
//!
//!   cargo run --manifest-path probes/siwc/Cargo.toml -- selftest
//!   cargo run --manifest-path probes/siwc/Cargo.toml -- login laptop
//!   cargo run --manifest-path probes/siwc/Cargo.toml -- login server
//!   cargo run --manifest-path probes/siwc/Cargo.toml -- check
//!   cargo run --manifest-path probes/siwc/Cargo.toml -- exec laptop COMMAND...
//!   cargo run --manifest-path probes/siwc/Cargo.toml -- logout server
//!
//! `login` opens the browser. `laptop` and `server` are two host ids on this
//! machine; `server` stands for the credentials that would be moved. `exec`
//! runs a command with SIWC_ACCESS_TOKEN set. Tokens, the account and the
//! authorization URL are never printed. State is in
//! ~/.local/state/mh-probe-siwc, only readable by the user.

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_lc_rs::{digest, rand, signature};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type Result<T> = std::result::Result<T, String>;

const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const REVOKE: &str = "https://auth.openai.com/api/accounts/oauth/revoke";
const JWKS: &str = "https://auth.openai.com/.well-known/jwks.json";
const API: &str = "https://api.openai.com/v1";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const FIRST_CLIENT: &str = "dynamic_agent_client";

static FAILED: AtomicUsize = AtomicUsize::new(0);

fn check(name: &str, ok: bool, detail: impl AsRef<str>) {
    if !ok {
        FAILED.fetch_add(1, Ordering::Relaxed);
    }
    println!(
        "  [{}] {name}: {}",
        if ok { "ok" } else { "FAIL" },
        detail.as_ref()
    );
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    rand::fill(&mut bytes).unwrap();
    bytes
}

fn challenge(verifier: &str) -> String {
    B64.encode(digest::digest(&digest::SHA256, verifier.as_bytes()))
}

/// `urn:uuid:` with a version 4 UUID.
fn new_host_id() -> String {
    let mut b: [u8; 16] = random();
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

// State on disk.

fn path(name: &str) -> PathBuf {
    let home = std::env::var("HOME").unwrap();
    PathBuf::from(home)
        .join(".local/state/mh-probe-siwc")
        .join(name)
}

fn load(name: &str) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path(name)).ok()?).ok()
}

/// Written next to the target, then renamed over it.
fn save(name: &str, value: &Value) -> Result<()> {
    let target = path(name);
    let text = |e: std::io::Error| format!("write {}: {e}", target.display());
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(target.parent().unwrap())
        .map_err(text)?;
    let part = target.with_extension("part");
    let _ = std::fs::remove_file(&part);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&part)
        .map_err(text)?;
    std::io::Write::write_all(&mut file, value.to_string().as_bytes()).map_err(text)?;
    file.sync_all().map_err(text)?;
    std::fs::rename(&part, &target).map_err(text)
}

/// The host id of a slot, made when it is first needed.
fn host_id(slot: &str) -> Result<String> {
    let mut hosts = load("hosts.json").unwrap_or_else(|| json!({}));
    if let Some(id) = hosts[slot].as_str() {
        return Ok(id.into());
    }
    let id = new_host_id();
    hosts[slot] = json!(id);
    save("hosts.json", &hosts)?;
    Ok(id)
}

// HTTP.

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(90))
        .user_agent("agent-probe/1.0")
        .build()
        .unwrap()
}

/// The machine-readable part of an error body. The rest could name the account.
fn code(body: &str) -> String {
    let Ok(body) = serde_json::from_str::<Value>(body) else {
        return format!("(not JSON, {} bytes)", body.len());
    };
    let error = &body["error"];
    if error.is_object() {
        return format!(
            "code={} type={} param={}",
            error["code"], error["type"], error["param"]
        );
    }
    let keys: Vec<&String> = body
        .as_object()
        .map(|o| o.keys().collect())
        .unwrap_or_default();
    format!("error={error} keys={keys:?}")
}

async fn form(url: &str, fields: &[(&str, &str)]) -> Result<(u16, String)> {
    let response = http()
        .post(url)
        .form(fields)
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    let status = response.status().as_u16();
    Ok((status, response.text().await.unwrap_or_default()))
}

// The ID token.

fn part(text: &str) -> Result<Value> {
    let bytes = B64.decode(text).map_err(|_| "a part is not base64url")?;
    serde_json::from_slice(&bytes).map_err(|_| "a part is not JSON".into())
}

/// Checks signature, issuer, audience, expiry and nonce. Returns the claims.
fn verify(token: &str, jwks: &Value, audience: &str, nonce: Option<&str>) -> Result<Value> {
    let parts: Vec<&str> = token.split('.').collect();
    let [header, claims, sig] = parts[..] else {
        return Err("not three parts".into());
    };
    let head = part(header)?;
    if head["alg"] != "RS256" {
        return Err(format!("alg is {}", head["alg"]));
    }
    let key = jwks["keys"]
        .as_array()
        .and_then(|keys| {
            keys.iter()
                .find(|k| k["kid"] == head["kid"] && k["kty"] == "RSA")
        })
        .ok_or("no key with this kid")?;
    let number = |name: &str| {
        B64.decode(key[name].as_str().unwrap_or(""))
            .map_err(|_| "bad key")
    };
    let sig = B64.decode(sig).map_err(|_| "signature is not base64url")?;
    signature::RsaPublicKeyComponents {
        n: number("n")?,
        e: number("e")?,
    }
    .verify(
        &signature::RSA_PKCS1_2048_8192_SHA256,
        format!("{header}.{claims}").as_bytes(),
        &sig,
    )
    .map_err(|_| "the signature is wrong")?;
    let claims = part(claims)?;
    let audience_ok = claims["aud"] == audience
        || claims["aud"]
            .as_array()
            .is_some_and(|a| a.iter().any(|a| a == audience));
    if claims["iss"] != ISSUER {
        return Err("wrong issuer".into());
    }
    if !audience_ok {
        return Err("wrong audience".into());
    }
    if claims["exp"].as_u64().is_none_or(|exp| exp <= now()) {
        return Err("expired".into());
    }
    if nonce.is_some_and(|nonce| claims["nonce"] != nonce) {
        return Err("wrong nonce".into());
    }
    Ok(claims)
}

// The callback.

/// Waits for the browser on /auth/callback. Anything else, such as a request
/// for the icon, gets a 404.
async fn callback(listener: &TcpListener) -> Result<Vec<(String, String)>> {
    loop {
        let (mut socket, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let mut request = Vec::new();
        let mut buffer = [0; 4096];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < 65536 {
            match tokio::time::timeout(Duration::from_secs(5), socket.read(&mut buffer)).await {
                Ok(Ok(n)) if n > 0 => request.extend_from_slice(&buffer[..n]),
                _ => break,
            }
        }
        let text = String::from_utf8_lossy(&request);
        let target = text.split(' ').nth(1).unwrap_or("").to_string();
        let found = target.starts_with("/auth/callback?");
        let (status, body) = if found {
            (
                "200 OK",
                "The probe has the answer. You can close this tab.",
            )
        } else {
            ("404 Not Found", "")
        };
        let answer = format!(
            "HTTP/1.1 {status}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nreferrer-policy: no-referrer\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = socket.write_all(answer.as_bytes()).await;
        let _ = socket.shutdown().await;
        if found {
            let url = reqwest::Url::parse(&format!("http://127.0.0.1{target}"))
                .map_err(|e| e.to_string())?;
            return Ok(url.query_pairs().into_owned().collect());
        }
    }
}

async fn login(slot: &str) -> Result<()> {
    let host = host_id(slot)?;
    let saved = load("client.json").and_then(|c| c["client_id"].as_str().map(String::from));
    let first = saved.is_none();
    let sent = saved.unwrap_or_else(|| FIRST_CLIENT.into());
    let (state, nonce, verifier) = (
        B64.encode(random::<32>()),
        B64.encode(random::<32>()),
        B64.encode(random::<48>()),
    );
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| e.to_string())?;
    let redirect = format!(
        "http://127.0.0.1:{}/auth/callback",
        listener.local_addr().unwrap().port()
    );
    let hashed = challenge(&verifier);
    let mut query = vec![
        ("client_id", sent.as_str()),
        ("ext_agent_host_id", &host),
        ("response_type", "code"),
        ("redirect_uri", &redirect),
        ("scope", SCOPE),
        ("resource", API),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge_method", "S256"),
        ("code_challenge", &hashed),
    ];
    if first {
        query.push(("agent_name_hint", "mh"));
    }
    let url = reqwest::Url::parse_with_params(AUTHORIZE, &query).map_err(|e| e.to_string())?;
    println!(
        "login {slot}: {}, host id {host}",
        if first {
            "new registration"
        } else {
            "issued client id"
        }
    );
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let opened = std::process::Command::new(opener)
        .arg(url.as_str())
        .status();
    if !opened.is_ok_and(|s| s.success()) {
        return Err("could not open the browser".into());
    }
    println!("  waiting for the browser, at most 5 minutes");
    let answer = tokio::time::timeout(Duration::from_secs(300), callback(&listener))
        .await
        .map_err(|_| "no callback within 5 minutes")??;
    let get = |name: &str| {
        answer
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let names: Vec<&str> = answer.iter().map(|(k, _)| k.as_str()).collect();
    if get("state") != Some(&state) {
        return Err(format!("the state is wrong; callback has {names:?}"));
    }
    if let Some(error) = get("error") {
        return Err(format!("refused: {error}"));
    }
    check(
        "callback",
        true,
        format!("fields {names:?}, iss {:?}", get("iss")),
    );
    let client_id = match (first, get("client_id")) {
        (true, Some(id)) if id != FIRST_CLIENT => id.to_string(),
        (true, _) => return Err("the registration returned no client id".into()),
        (false, Some(id)) if id != sent => return Err("a different client id came back".into()),
        (false, _) => sent.clone(),
    };
    let (status, body) = form(
        TOKEN,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", &client_id),
            ("code", get("code").ok_or("no code")?),
            ("code_verifier", &verifier),
            ("redirect_uri", &redirect),
            ("resource", API),
        ],
    )
    .await?;
    if status != 200 {
        return Err(format!("code exchange: {status} {}", code(&body)));
    }
    let tokens: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let jwks: Value = http()
        .get(JWKS)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let claims = verify(
        tokens["id_token"].as_str().unwrap_or(""),
        &jwks,
        &client_id,
        Some(&nonce),
    )?;
    check(
        "ID token",
        true,
        "signature, issuer, audience, expiry and nonce",
    );
    if first {
        save("client.json", &json!({"client_id": client_id}))?;
    }
    store(
        slot,
        &client_id,
        &tokens,
        claims["sub"].as_str().ok_or("no sub")?,
    )?;
    describe(&tokens);
    Ok(())
}

fn store(slot: &str, client_id: &str, tokens: &Value, sub: &str) -> Result<()> {
    let mut record = tokens.clone();
    record["client_id"] = json!(client_id);
    record["sub"] = json!(sub);
    record["saved_at"] = json!(now());
    save(&format!("{slot}.json"), &record)
}

fn has_plan(tokens: &Value) -> bool {
    tokens["scope"]
        .as_str()
        .unwrap_or("")
        .split(' ')
        .any(|s| s == PLAN_SCOPE)
}

/// Field names and lifetimes, no values that belong to the account.
fn describe(tokens: &Value) {
    let keys: Vec<&String> = tokens.as_object().unwrap().keys().collect();
    let earliest = tokens["earliest_refresh_at"]
        .as_u64()
        .map(|at| at as i64 - now() as i64);
    check(
        "plan scope granted",
        has_plan(tokens),
        format!("{}", tokens["scope"]),
    );
    println!(
        "  [--] fields {keys:?}, expires_in {}, earliest refresh in {earliest:?} s",
        tokens["expires_in"]
    );
}

// Using a slot.

fn record(slot: &str) -> Result<Value> {
    load(&format!("{slot}.json")).ok_or(format!("no tokens for {slot}; run login {slot} first"))
}

fn field<'a>(record: &'a Value, name: &str) -> &'a str {
    record[name].as_str().unwrap_or("")
}

async fn refresh(slot: &str) -> Result<Value> {
    let old = record(slot)?;
    let (status, body) = form(
        TOKEN,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", field(&old, "client_id")),
            ("refresh_token", field(&old, "refresh_token")),
            ("resource", API),
        ],
    )
    .await?;
    if status != 200 {
        return Err(format!("{status} {}", code(&body)));
    }
    let mut tokens: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    // Saved first: the old refresh token no longer works.
    for name in ["id_token", "scope"] {
        if tokens[name].is_null() {
            tokens[name] = old[name].clone();
        }
    }
    store(slot, field(&old, "client_id"), &tokens, field(&old, "sub"))?;
    Ok(tokens)
}

async fn models(token: &str) -> Result<Vec<String>> {
    let response = http()
        .get(format!("{API}/models"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    if status != 200 {
        return Err(format!("{status} {}", code(&body)));
    }
    let body: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let list = body["models"].as_array().ok_or("no `models` array")?;
    Ok(list
        .iter()
        .filter(|m| m["visibility"] == "list")
        .filter_map(|m| m["slug"].as_str().map(String::from))
        .collect())
}

async fn infer(token: &str, model: &str) -> Result<()> {
    let body = json!({"model": model, "store": false, "stream": true,
        "input": [{"role": "user", "content": "Say exactly: hi"}]});
    let response = http()
        .post(format!("{API}/responses"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    if status != 200 {
        return Err(format!("{status} {}", code(&text)));
    }
    let last = text
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("data: "))
        .unwrap_or("{}");
    let last: Value = serde_json::from_str(last).unwrap_or_default();
    if last["type"] == "response.completed" {
        return Ok(());
    }
    Err(format!(
        "ended with {} {}",
        last["type"], last["response"]["error"]["code"]
    ))
}

fn say(result: &Result<impl Sized>) -> String {
    result
        .as_ref()
        .err()
        .cloned()
        .unwrap_or_else(|| "works".into())
}

/// The questions of llm-auth.md about two hosts under one client id.
async fn questions() -> Result<()> {
    let (laptop, server) = (record("laptop")?, record("server")?);
    println!("\n1. Two sign-ins, one client id, two host ids");
    check(
        "same client id",
        laptop["client_id"] == server["client_id"],
        "issued once, used twice",
    );
    check(
        "same account",
        laptop["sub"] == server["sub"],
        "`sub` of both ID tokens",
    );
    let (a, b) = (
        field(&laptop, "access_token"),
        field(&server, "access_token"),
    );
    let (seen, other) = tokio::join!(models(a), models(b));
    let list = seen.clone().unwrap_or_default();
    check(
        "laptop lists models",
        seen.is_ok(),
        if seen.is_ok() {
            list.join(" ")
        } else {
            say(&seen)
        },
    );
    check("server lists models", other.is_ok(), say(&other));
    let model = std::env::var("PROBE_MODEL")
        .ok()
        .or_else(|| list.iter().find(|m| m.contains("luna")).cloned())
        .or_else(|| list.first().cloned())
        .ok_or("no model to use")?;
    let (x, y) = tokio::join!(infer(a, &model), infer(b, &model));
    check(
        &format!("laptop, one answer from {model}"),
        x.is_ok(),
        say(&x),
    );
    check(
        &format!("server, one answer from {model}"),
        y.is_ok(),
        say(&y),
    );

    println!("\n2. Refreshing one does not touch the other");
    let new = refresh("server").await;
    check("server refreshes", new.is_ok(), say(&new));
    if let Ok(new) = &new {
        describe(new);
        check(
            "the refresh token was replaced",
            new["refresh_token"] != server["refresh_token"],
            "compared, not shown",
        );
        let (fresh, old, other) = tokio::join!(
            infer(field(new, "access_token"), &model),
            models(b),
            models(a)
        );
        check("server, new access token", fresh.is_ok(), say(&fresh));
        println!(
            "  [--] server, access token from before the refresh: {}",
            say(&old)
        );
        check(
            "laptop, access token from before",
            other.is_ok(),
            say(&other),
        );
    }
    let new = refresh("laptop").await;
    check("laptop refreshes", new.is_ok(), say(&new));
    let again = refresh("server").await;
    check("server refreshes again", again.is_ok(), say(&again));
    Ok(())
}

async fn logout(slot: &str) -> Result<()> {
    let old = record(slot)?;
    let (status, body) = form(
        REVOKE,
        &[
            ("token", field(&old, "refresh_token")),
            ("token_type_hint", "refresh_token"),
            ("client_id", field(&old, "client_id")),
        ],
    )
    .await?;
    check(
        "revoked",
        status == 200,
        format!("{status}, body of {} bytes", body.len()),
    );
    let after = refresh(slot).await;
    check("the refresh token is dead", after.is_err(), say(&after));
    if after.is_ok() {
        return Err("still alive; tokens kept".into());
    }
    let access = models(field(&old, "access_token")).await;
    println!("  [--] access token after the revocation: {}", say(&access));
    let other = if slot == "server" { "laptop" } else { "server" };
    if record(other).is_ok() {
        let refreshed = refresh(other).await;
        check(
            &format!("{other} still refreshes"),
            refreshed.is_ok(),
            say(&refreshed),
        );
    }
    if status == 200 {
        std::fs::remove_file(path(&format!("{slot}.json"))).map_err(|e| e.to_string())?;
        println!("  [--] tokens of {slot} deleted; client id and host id kept");
    }
    Ok(())
}

/// What can be checked without an account.
async fn selftest() -> Result<()> {
    // RFC 7636, appendix B.
    check(
        "PKCE",
        challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk")
            == "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
        "the example of RFC 7636",
    );
    let id = new_host_id();
    check(
        "host id",
        id.len() == 45 && id.as_bytes()[23] == b'4' && id != new_host_id(),
        &id,
    );

    // A key pair made here, so every check of the ID token can fail on its own.
    use aws_lc_rs::signature::KeyPair;
    let pair = aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap();
    let public = pair.public_key();
    let jwks = json!({"keys": [{"kid": "k", "kty": "RSA",
        "n": B64.encode(public.modulus().big_endian_without_leading_zero()),
        "e": B64.encode(public.exponent().big_endian_without_leading_zero())}]});
    let sign = |claims: Value, alg: &str| {
        let text = format!(
            "{}.{}",
            B64.encode(json!({"alg": alg, "kid": "k"}).to_string()),
            B64.encode(claims.to_string())
        );
        let mut sig = vec![0; pair.public_modulus_len()];
        pair.sign(
            &signature::RSA_PKCS1_SHA256,
            &rand::SystemRandom::new(),
            text.as_bytes(),
            &mut sig,
        )
        .unwrap();
        format!("{text}.{}", B64.encode(sig))
    };
    let good = json!({"iss": ISSUER, "aud": "c", "exp": now() + 60, "nonce": "n", "sub": "s"});
    let with = |name: &str, value: Value| {
        let mut claims = good.clone();
        claims[name] = value;
        sign(claims, "RS256")
    };
    let token = sign(good.clone(), "RS256");
    check(
        "a good ID token",
        verify(&token, &jwks, "c", Some("n")).is_ok(),
        "accepted",
    );
    let mut parts: Vec<String> = token.split('.').map(String::from).collect();
    parts[1] = B64.encode(
        json!({"iss": ISSUER, "aud": "c", "exp": now() + 60, "nonce": "n", "sub": "x"}).to_string(),
    );
    for (name, token, want) in [
        ("changed claims", parts.join("."), "the signature is wrong"),
        ("alg none", sign(good.clone(), "none"), "alg is \"none\""),
        (
            "wrong issuer",
            with("iss", json!("https://example.com")),
            "wrong issuer",
        ),
        ("wrong audience", with("aud", json!("d")), "wrong audience"),
        ("expired", with("exp", json!(now() - 1)), "expired"),
        ("wrong nonce", with("nonce", json!("m")), "wrong nonce"),
    ] {
        let result = verify(&token, &jwks, "c", Some("n")).map(|_| ());
        check(name, result == Err(want.into()), say(&result));
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let browser = async {
        let icon = reqwest::get(format!("{base}/favicon.ico"))
            .await
            .unwrap()
            .status();
        let page = reqwest::get(format!("{base}/auth/callback?code=a%2Bb&state=s"))
            .await
            .unwrap()
            .status();
        (icon.as_u16(), page.as_u16())
    };
    let (got, statuses) = tokio::join!(callback(&listener), browser);
    let want = vec![("code".into(), "a+b".into()), ("state".into(), "s".into())];
    check(
        "callback listener",
        got == Ok(want) && statuses == (404, 200),
        format!("icon and callback got {statuses:?}"),
    );

    let live: Value = http()
        .get(format!("{ISSUER}/.well-known/openid-configuration"))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let same = live["authorization_endpoint"] == AUTHORIZE
        && live["token_endpoint"] == TOKEN
        && live["revocation_endpoint"] == REVOKE
        && live["jwks_uri"] == JWKS
        && live["issuer"] == ISSUER;
    check(
        "discovery document",
        same,
        "the same endpoints as in this program",
    );
    let (status, body) = form(
        TOKEN,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", "none"),
            ("refresh_token", "none"),
            ("resource", API),
        ],
    )
    .await?;
    check(
        "token endpoint refuses a made-up token",
        (400..500).contains(&status),
        format!("{status} {}", code(&body)),
    );
    let refused = models("not-a-token").await;
    check(
        "API refuses a made-up token",
        refused.is_err(),
        say(&refused),
    );
    Ok(())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match words[..] {
        ["selftest"] => selftest().await,
        ["login", slot @ ("laptop" | "server")] => login(slot).await,
        ["check"] => questions().await,
        ["logout", slot @ ("laptop" | "server")] => logout(slot).await,
        ["exec", slot @ ("laptop" | "server"), program, ..] => match record(slot) {
            Ok(tokens) => {
                let status = std::process::Command::new(program)
                    .args(&args[3..])
                    .env("SIWC_ACCESS_TOKEN", field(&tokens, "access_token"))
                    .status();
                status.map(|_| ()).map_err(|e| e.to_string())
            }
            Err(e) => Err(e),
        },
        _ => Err("usage: selftest | login SLOT | check | exec SLOT COMMAND... | logout SLOT; SLOT is laptop or server".into()),
    };
    if let Err(error) = &result {
        println!("  [FAIL] {error}");
    }
    let failed = FAILED.load(Ordering::Relaxed) + usize::from(result.is_err());
    std::process::exit(i32::from(failed != 0));
}
