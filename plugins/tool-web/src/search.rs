use std::path::Path;
use std::time::Duration;

use reqwest::{Client, Url, header::HeaderValue, redirect::Policy};
use serde::Deserialize;
use serde_json::Value;

pub const ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
pub const MAX_QUERY: usize = 400;
pub const MAX_COUNT: usize = 10;
const MAX_BODY: usize = 1024 * 1024;

pub fn key(config_dir: &Path) -> Option<String> {
    mh_profile::env_key(config_dir, "BRAVE_SEARCH_API_KEY").or_else(|| {
        std::fs::read_to_string(config_dir.join("brave-search.key"))
            .ok()
            .filter(|s| !s.trim().is_empty())
    })
}

pub fn client() -> reqwest::Result<Client> {
    Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(Policy::none())
        .user_agent(concat!("mh/", env!("CARGO_PKG_VERSION")))
        .build()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    query: String,
    count: Option<usize>,
}

pub async fn run(
    client: &Client,
    endpoint: &str,
    key: &str,
    args: Value,
) -> Result<String, String> {
    let args: Search =
        serde_json::from_value(args).map_err(|e| format!("the arguments are wrong: {e}"))?;
    let query = args.query.trim();
    let count = args.count.unwrap_or(5);
    if query.is_empty() || query.chars().count() > MAX_QUERY {
        return Err(format!("query must have 1 to {MAX_QUERY} characters"));
    }
    if !(1..=MAX_COUNT).contains(&count) {
        return Err(format!("count must be between 1 and {MAX_COUNT}"));
    }
    let mut url = Url::parse(endpoint).map_err(|_| "invalid search endpoint")?;
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("count", &count.to_string())
        .append_pair("text_decorations", "false")
        .append_pair("result_filter", "web");
    let mut token =
        HeaderValue::from_str(key.trim()).map_err(|_| "invalid Brave Search API key")?;
    token.set_sensitive(true);
    let mut response = client
        .get(url)
        .header("X-Subscription-Token", token)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("cannot reach Brave Search: {}", e.without_url()))?;
    if !response.status().is_success() {
        return Err(format!(
            "Brave Search returned HTTP {}",
            response.status().as_u16()
        ));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "cannot read the search results")?
    {
        if body.len() + chunk.len() > MAX_BODY {
            return Err("the search response is too large".into());
        }
        body.extend_from_slice(&chunk);
    }
    results(&body, count)
}

#[derive(Deserialize)]
struct Response {
    web: Option<Web>,
}

#[derive(Deserialize)]
struct Web {
    results: Vec<Hit>,
}

#[derive(Deserialize)]
struct Hit {
    title: String,
    url: String,
    #[serde(default)]
    description: String,
}

fn results(bytes: &[u8], count: usize) -> Result<String, String> {
    let response: Response =
        serde_json::from_slice(bytes).map_err(|_| "invalid Brave Search response")?;
    let mut hits = Vec::new();
    for hit in response.web.into_iter().flat_map(|web| web.results) {
        let Ok(url) = Url::parse(&hit.url) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https") || url.as_str().len() > 4096 {
            continue;
        }
        let title: String = hit.title.chars().take(250).collect();
        let snippet: String = hit.description.chars().take(600).collect();
        hits.push(format!("{}. {title}\n{url}\n{snippet}", hits.len() + 1));
        if hits.len() == count {
            break;
        }
    }
    if hits.is_empty() {
        return Ok("No web results.".into());
    }
    Ok(hits.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn a_query_is_encoded_and_only_the_header_has_the_key() {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/web/search", server.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut socket, _) = server.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let n = socket.read_buf(&mut request).await.unwrap();
                assert_ne!(n, 0);
            }
            let body = json!({"web": {"results": [
                {"title":"A", "url":"https://example.org/a", "description":"summary"},
                {"title":"B", "url":"https://example.org/b"}
            ]}})
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8(request).unwrap()
        });
        let args = json!({"query":"中文 &count=4", "count":1});
        let answer = run(&client().unwrap(), &endpoint, "secret\n", args)
            .await
            .unwrap();
        let request = task.await.unwrap();
        let path = request.split_whitespace().nth(1).unwrap();
        let url = Url::parse(&endpoint).unwrap().join(path).unwrap();
        let pairs: Vec<_> = url.query_pairs().collect();
        assert_eq!(pairs[0], ("q".into(), "中文 &count=4".into()));
        assert_eq!(pairs[1], ("count".into(), "1".into()));
        assert!(!path.contains("secret"));
        assert!(
            request
                .to_lowercase()
                .contains("x-subscription-token: secret\r\n")
        );
        assert_eq!(answer, "1. A\nhttps://example.org/a\nsummary");
    }

    #[tokio::test]
    async fn bad_arguments_are_refused_before_the_request() {
        let client = client().unwrap();
        for args in [
            json!({"query":"  "}),
            json!({"query":"x","count":0}),
            json!({"query":"x","count":11}),
            json!({"query":"x","url":"https://example.org"}),
        ] {
            let error = run(&client, "", "secret", args).await.unwrap_err();
            assert!(!error.contains("endpoint") && !error.contains("secret"));
        }
    }

    #[test]
    fn empty_results_and_bad_responses() {
        assert_eq!(
            results(br#"{"web":{"results":[]}}"#, 5).unwrap(),
            "No web results."
        );
        assert!(results(b"not json", 5).is_err());
        let bad = br#"{"web":{"results":[{"title":"x","url":"javascript:bad"}]}}"#;
        assert_eq!(results(bad, 5).unwrap(), "No web results.");
    }
}
