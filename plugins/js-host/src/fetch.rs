//! `fetch` for plugins.

use std::time::Duration;

use reqwest::{Client, Method};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::permissions::Permissions;

/// The largest body of a response. It also has to fit into the memory of the plugin.
const MAX_BODY: usize = 16 << 20;

#[derive(Deserialize)]
pub struct Request {
    url: String,
    method: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
}

pub fn client() -> reqwest::Result<Client> {
    Client::builder()
        // Neither regular nor authenticated requests may follow an unchecked redirect.
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .user_agent(concat!("mh/", env!("CARGO_PKG_VERSION")))
        .build()
}

/// `limit` is for the whole request with its response.
pub async fn fetch(
    http: Client,
    request: Request,
    limit: Duration,
    permissions: &Permissions,
) -> Result<Value, String> {
    let url = reqwest::Url::parse(&request.url).map_err(|_| "invalid fetch URL")?;
    if !permissions.allows_url(&url) {
        return Err("network origin not granted".into());
    }
    let method: Method = request.method.to_uppercase().parse().map_err(text)?;
    let mut builder = http.request(method, url).timeout(limit);
    for (name, value) in &request.headers {
        if name.eq_ignore_ascii_case("host") {
            return Err("fetch cannot change the host".into());
        }
        builder = builder.header(name, value);
    }
    if let Some(body) = request.body {
        builder = builder.body(body);
    }
    let mut response = builder.send().await.map_err(whole)?;
    let status = response.status();
    let url = response.url().to_string();
    let headers = response.headers();
    let headers: Vec<_> = headers
        .keys()
        .map(|name| {
            let values = headers.get_all(name).iter();
            let values = values.map(|value| String::from_utf8_lossy(value.as_bytes()));
            (
                name.as_str().to_string(),
                values.collect::<Vec<_>>().join(", "),
            )
        })
        .collect();
    let mut body = Vec::new();
    while let Some(part) = response.chunk().await.map_err(whole)? {
        if body.len() + part.len() > MAX_BODY {
            return Err(format!("the response is larger than {} MB", MAX_BODY >> 20));
        }
        body.extend_from_slice(&part);
    }
    Ok(json!({
        "status": status.as_u16(),
        "statusText": status.canonical_reason().unwrap_or_default(),
        "url": url,
        "headers": headers,
        "body": String::from_utf8_lossy(&body),
    }))
}

fn text(error: impl std::error::Error) -> String {
    error.to_string()
}

/// The error with its causes: the text of `reqwest` alone does not say what went wrong.
fn whole(error: reqwest::Error) -> String {
    format!("{:#}", anyhow::Error::new(error))
}
