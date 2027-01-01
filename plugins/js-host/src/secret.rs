//! Profile-owned GET requests. The plugin selects a binding, never its parameters.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use contract_llm::Secret;
use reqwest::header::HeaderValue;
use reqwest::{Client, Request, Url};
use rustix::fs::{Mode, OFlags, open, openat};
use serde::Deserialize;
use serde_json::Value;

const MAX_KEY: usize = 8 * 1024;
const MAX_BODY: usize = 2 * 1024 * 1024;
const KEY_ERROR: &str = "secret credential unavailable or invalid";
const URL_ERROR: &str = "invalid secret endpoint";
const HTTP_ERROR: &str = "secret request failed";
const RESPONSE_ERROR: &str = "invalid secret response";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    env: Option<String>,
    key_file: Option<String>,
    url: String,
    #[serde(default)]
    auth: Auth,
}

// Even an invalid profile can contain credentials in its URL.
impl fmt::Debug for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Binding").finish_non_exhaustive()
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Auth {
    #[default]
    Bearer,
    XApiKey,
    XAuthToken,
}

impl Binding {
    pub fn validate(&self) -> Result<(), String> {
        self.endpoint().map(|_| ())
    }

    fn endpoint(&self) -> Result<Url, String> {
        if self.env.is_none() && self.key_file.is_none() {
            return Err("secret binding requires env or key_file".into());
        }
        if let Some(name) = &self.env
            && (!matches!(
                name.as_bytes().first(),
                Some(b'a'..=b'z' | b'A'..=b'Z' | b'_')
            ) || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
        {
            return Err("invalid secret env name".into());
        }
        if let Some(name) = &self.key_file
            && (matches!(name.as_str(), "" | "." | "..")
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_')))
        {
            return Err("invalid secret key_file basename".into());
        }

        // Reject even empty userinfo and ambiguous forms before URL normalization.
        let (scheme, rest) = self.url.split_once("://").ok_or(URL_ERROR)?;
        if !scheme.eq_ignore_ascii_case("https") {
            return Err(URL_ERROR.into());
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.is_empty()
            || authority.contains('@')
            || self.url.contains('\\')
            || self
                .url
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(URL_ERROR.into());
        }
        let url = Url::parse(&self.url).map_err(|_| URL_ERROR)?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(URL_ERROR.into());
        }
        Ok(url)
    }

    /// `http` must have redirects disabled: checking the final status alone cannot
    /// prevent a client from forwarding a custom authentication header.
    pub async fn request(
        &self,
        config_dir: &Path,
        http: &Client,
        limit: Duration,
    ) -> Result<Value, String> {
        let url = self.endpoint()?;
        let dir = config_dir.to_owned();
        let env = self.env.clone();
        let file = self.key_file.clone();
        let key =
            tokio::task::spawn_blocking(move || load_key(&dir, env.as_deref(), file.as_deref()))
                .await
                .map_err(|_| KEY_ERROR)??;
        let request = self.auth.build(http, url, &key, limit)?;
        let mut response = http.execute(request).await.map_err(|_| HTTP_ERROR)?;
        if !response.status().is_success() {
            return Err(HTTP_ERROR.into());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| HTTP_ERROR)? {
            if chunk.len() > MAX_BODY - body.len() {
                return Err(RESPONSE_ERROR.into());
            }
            body.extend_from_slice(&chunk);
        }
        parse_response(&body, &key)
    }
}

// Called only with validated source names. Resolve afresh for each request.
fn load_key(dir: &Path, env: Option<&str>, file: Option<&str>) -> Result<Secret, String> {
    if !dir.is_absolute() {
        return Err(KEY_ERROR.into());
    }
    let value = match env.and_then(|name| mh_profile::env_key(dir, name)) {
        Some(value) => value,
        None => read_key_file(dir, file.ok_or(KEY_ERROR)?).ok_or(KEY_ERROR)?,
    };
    let value = value.trim();
    if value.is_empty()
        || value.len() > MAX_KEY
        || !value.bytes().all(|c| c.is_ascii_graphic() || c == b' ')
    {
        return Err(KEY_ERROR.into());
    }
    Ok(Secret::new(value))
}

fn read_key_file(dir: &Path, name: &str) -> Option<String> {
    // Pin keys/ and inspect the opened file, not a path checked before open.
    // NONBLOCK avoids waiting for a writer if the entry is a FIFO.
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let keys = open(dir.join("keys"), flags | OFlags::DIRECTORY, Mode::empty()).ok()?;
    let file = File::from(openat(&keys, name, flags | OFlags::NOCTTY, Mode::empty()).ok()?);
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_KEY as u64 {
        return None;
    }
    let mut value = String::new();
    file.take(MAX_KEY as u64 + 1)
        .read_to_string(&mut value)
        .ok()?;
    (value.len() <= MAX_KEY).then_some(value)
}

impl Auth {
    fn build(
        &self,
        http: &Client,
        url: Url,
        key: &Secret,
        limit: Duration,
    ) -> Result<Request, String> {
        let (name, prefix) = match self {
            Self::Bearer => ("authorization", "Bearer "),
            Self::XApiKey => ("x-api-key", ""),
            Self::XAuthToken => ("x-auth-token", ""),
        };
        let mut value =
            HeaderValue::from_str(&format!("{prefix}{}", key.expose())).map_err(|_| KEY_ERROR)?;
        value.set_sensitive(true);
        http.get(url)
            .header(name, value)
            .timeout(limit)
            .build()
            .map_err(|_| HTTP_ERROR.into())
    }
}

fn parse_response(body: &[u8], key: &Secret) -> Result<Value, String> {
    let text = std::str::from_utf8(body).map_err(|_| RESPONSE_ERROR)?;
    if text.contains(key.expose()) {
        return Err(RESPONSE_ERROR.into());
    }
    let value = serde_json::from_str(text).map_err(|_| RESPONSE_ERROR)?;
    // JSON escapes can hide a credential from a scan of the wire bytes.
    if reflects(&value, key.expose()) {
        return Err(RESPONSE_ERROR.into());
    }
    Ok(value)
}

fn reflects(value: &Value, key: &str) -> bool {
    match value {
        Value::String(s) => s.contains(key),
        Value::Array(items) => items.iter().any(|v| reflects(v, key)),
        Value::Object(map) => map.iter().any(|(k, v)| k.contains(key) || reflects(v, key)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn profile() -> Value {
        json!({"key_file":"dummy.key", "url":"https://example.invalid/status?q=1"})
    }

    fn binding(profile: Value) -> Binding {
        serde_json::from_value(profile).unwrap()
    }

    #[test]
    fn validates_profile_before_use() {
        binding(profile()).validate().unwrap();
        let mut p = profile();
        p["key_file"] = Value::Null;
        assert!(binding(p.clone()).validate().is_err());
        p["env"] = json!("_DUMMY_1");
        binding(p).validate().unwrap();
        for (field, bad) in [
            ("env", vec!["", "1KEY", "A=B", "A B", "A-B", "A\n"]),
            (
                "key_file",
                vec!["", ".", "..", "../dummy", "/dummy", "a/b", "a\\b", "a\0b"],
            ),
            (
                "url",
                vec![
                    "/local",
                    "http://example.invalid",
                    "https:///",
                    "https://user:dummy@example.invalid",
                    "https://@example.invalid",
                    "https://example.invalid/#",
                ],
            ),
        ] {
            for value in bad {
                let mut p = profile();
                p[field] = json!(value);
                assert!(binding(p).validate().is_err(), "{field}: {value:?}");
            }
        }
        for field in ["method", "headers", "auth"] {
            let mut p = profile();
            p[field] = json!("unsupported");
            assert!(serde_json::from_value::<Binding>(p).is_err());
        }
    }

    #[test]
    fn reloads_keys_and_rejects_unsafe_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let keys = dir.join("keys");
        fs::create_dir(&keys).unwrap();
        let path = keys.join("dummy.key");
        let read = || load_key(dir, None, Some("dummy.key"));
        assert_eq!(read().unwrap_err(), KEY_ERROR);
        assert!(load_key(Path::new("."), None, Some("dummy.key")).is_err());
        for bad in [
            " \n".to_owned(),
            "dummy\r\ninjection".to_owned(),
            "x".repeat(MAX_KEY + 1),
        ] {
            fs::write(&path, bad).unwrap();
            assert_eq!(read().unwrap_err(), KEY_ERROR);
        }
        fs::write(&path, "first-dummy\n").unwrap();
        assert_eq!(read().unwrap().expose(), "first-dummy");
        fs::write(&path, "second-dummy").unwrap();
        assert_eq!(read().unwrap().expose(), "second-dummy");
        symlink(&path, keys.join("link")).unwrap();
        fs::create_dir(keys.join("subdir")).unwrap();
        for name in ["link", "subdir"] {
            assert_eq!(load_key(dir, None, Some(name)).unwrap_err(), KEY_ERROR);
        }
    }

    #[test]
    fn config_env_precedes_file_and_is_not_cached() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let name = format!("MH_DUMMY_BROKER_TEST_{}", std::process::id());
        assert!(std::env::var_os(&name).is_none());
        fs::create_dir(dir.join("keys")).unwrap();
        fs::write(dir.join("keys/dummy"), "fallback-dummy").unwrap();
        let read = || load_key(dir, Some(&name), Some("dummy")).unwrap();
        assert_eq!(read().expose(), "fallback-dummy");
        for value in ["dummy-one", "dummy-two"] {
            fs::write(dir.join(".env"), format!("{name}={value}\n")).unwrap();
            assert_eq!(read().expose(), value);
        }
    }

    #[test]
    fn builds_only_sensitive_gets() {
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let key = Secret::new("dummy-token");
        assert!(!format!("{key:?}").contains(key.expose()));
        for (auth, header, expected) in [
            (None, "authorization", "Bearer dummy-token"),
            (Some("bearer"), "authorization", "Bearer dummy-token"),
            (Some("x-api-key"), "x-api-key", "dummy-token"),
            (Some("x-auth-token"), "x-auth-token", "dummy-token"),
        ] {
            let mut p = profile();
            if let Some(auth) = auth {
                p["auth"] = json!(auth);
            }
            let b = binding(p);
            let req = b
                .auth
                .build(&http, b.endpoint().unwrap(), &key, Duration::from_secs(1))
                .unwrap();
            assert_eq!(req.method(), reqwest::Method::GET);
            assert!(req.body().is_none());
            assert_eq!(req.headers().len(), 1);
            assert_eq!(req.headers()[header], expected);
            assert!(req.headers()[header].is_sensitive());
            assert!(!format!("{req:?}").contains(key.expose()));
        }
    }

    #[test]
    fn sanitizes_invalid_profiles_and_reflections() {
        let mut p = profile();
        p["url"] = json!("https://dummy-token@example.invalid");
        let b = binding(p);
        assert!(!format!("{b:?}").contains("dummy-token"));
        assert_eq!(b.validate().unwrap_err(), URL_ERROR);
        let key = Secret::new("dummy-token");
        for body in [
            r#"{"nested":["Bearer dummy-token"]}"#,
            r#"{"nested":["Bearer dummy\u002dtoken"]}"#,
            r#"[{"prefix-\u0064ummy-token":false}]"#,
            "not JSON: private diagnostic",
        ] {
            assert_eq!(
                parse_response(body.as_bytes(), &key).unwrap_err(),
                RESPONSE_ERROR
            );
        }
        assert_eq!(
            parse_response(br#"{"ok":true}"#, &key).unwrap(),
            json!({"ok":true})
        );
    }
}
