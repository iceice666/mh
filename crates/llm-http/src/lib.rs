//! HTTP and SSE for the protocol plugins. What real servers do is in
//! `plans/milestones.md`, "HTTP 和 SSE 的結果".

use std::time::Duration;

use contract_llm::{LlmError, LlmErrorKind, ProtocolReply, ProtocolRequest};
use eventsource_stream::{EventStreamError, Eventsource as _};
use futures_util::StreamExt as _;
pub use reqwest::Client;
use reqwest::{RequestBuilder, Response, StatusCode};
use serde_json::Value;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest time without a byte. Gateways send comments while a model thinks.
const READ_TIMEOUT: Duration = Duration::from_secs(120);

/// The code for a plan of ChatGPT that is used up.
const PLAN_LIMIT: &str = "subscription_sharing_usage_limit_exceeded";

/// There is no limit for a whole request: it would cut a long reply.
pub fn client() -> reqwest::Result<Client> {
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        // The conversation and our own headers would go to the other server.
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("mh/", env!("CARGO_PKG_VERSION")))
        .build()
}

/// A request to `path` below the base URL, with the headers of the provider but
/// without the key.
pub fn post(http: &Client, request: &ProtocolRequest, path: &str) -> RequestBuilder {
    let builder = http.post(format!("{}/{path}", request.base_url));
    let headers = request.headers.iter();
    headers.fold(builder, |builder, (name, value)| {
        builder.header(name, value)
    })
}

/// Sends the request and gives each event to `read`, until it returns the reply. The
/// event `[DONE]` comes as a JSON string.
pub async fn stream(
    request: RequestBuilder,
    mut read: impl FnMut(&Value) -> Result<Option<ProtocolReply>, LlmError>,
) -> Result<ProtocolReply, LlmError> {
    let temporary = |message| LlmError::new(LlmErrorKind::Temporary, message);
    let response = request.send().await.map_err(lost)?;
    if !response.status().is_success() {
        return Err(refused(response).await);
    }
    // The type of the content is not checked: some streams come without one.
    let mut events = response.bytes_stream().eventsource();
    while let Some(event) = events.next().await {
        let event = event.map_err(|e| match e {
            EventStreamError::Transport(e) => lost(e),
            other => temporary(format!("broken stream: {other}")),
        })?;
        let data = match event.data.as_str() {
            "" => continue,
            "[DONE]" => Value::String(event.data),
            // Without this event, the reply could be wrong and nobody would know.
            text => serde_json::from_str(text)
                .map_err(|_| temporary("the stream has an event that is not JSON".into()))?,
        };
        if let Some(reply) = read(&data)? {
            return Ok(reply);
        }
    }
    // The body can end without an error although the reply is not whole.
    let message = "the stream ended before the reply was complete";
    Err(temporary(message.into()))
}

/// An error of the connection.
fn lost(error: reqwest::Error) -> LlmError {
    let what = if error.is_timeout() {
        "the provider did not answer in time"
    } else if error.is_connect() {
        "cannot connect to the provider"
    } else if error.is_builder() {
        let message = format!("the request is not valid: {}", error.without_url());
        return LlmError::new(LlmErrorKind::Refused, message);
    } else {
        "lost the connection to the provider"
    };
    let error = error.without_url();
    LlmError::new(LlmErrorKind::Temporary, format!("{what}: {error}"))
}

/// Reads a response that is not a success.
async fn refused(response: Response) -> LlmError {
    let status = response.status();
    let retry_after = response.headers().get("retry-after");
    let retry_after = retry_after
        .and_then(|value| value.to_str().ok()?.trim().parse().ok())
        .map(Duration::from_secs);
    let text = response.text().await.unwrap_or_default();
    let body = serde_json::from_str(&text).unwrap_or(Value::Null);
    let message = match message(&body) {
        Some(message) => message.to_string(),
        // It can be a page of HTML.
        None => text.chars().take(500).collect(),
    };
    let code = code(&body);
    let kind = kind_of(code).unwrap_or(match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => LlmErrorKind::Auth,
        StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS => LlmErrorKind::Temporary,
        status if status.is_server_error() => LlmErrorKind::Temporary,
        _ => LlmErrorKind::Refused,
    });
    let message = with_advice(code, message.trim());
    LlmError {
        kind,
        message: format!("{}: {message}", status.as_u16()),
        retry_after,
    }
}

/// The error in an event or a response.
pub fn error(from: &Value) -> LlmError {
    let code = code(from);
    let kind = kind_of(code).unwrap_or(LlmErrorKind::Refused);
    let message = message(from).or(code).unwrap_or("unknown error");
    LlmError::new(kind, with_advice(code, message))
}

fn code(body: &Value) -> Option<&str> {
    body["error"]["code"].as_str().or(body["code"].as_str())
}

/// What a code says about the error. The field `type` is of no use here: gateways send
/// `server_error` for a model that does not exist.
fn kind_of(code: Option<&str>) -> Option<LlmErrorKind> {
    Some(match code? {
        "context_length_exceeded" => LlmErrorKind::ContextOverflow,
        "token_revoked" => LlmErrorKind::Revoked,
        "rate_limit_exceeded"
        | "server_error"
        | "server_is_overloaded"
        | "slow_down"
        | "subscription_sharing_usage_unavailable"
        | "subscription_sharing_user_unavailable" => LlmErrorKind::Temporary,
        // A limit that does not go away soon.
        "insufficient_quota" => LlmErrorKind::Refused,
        code if code.starts_with("subscription_sharing_") => LlmErrorKind::Refused,
        _ => return None,
    })
}

/// The message of an error body. There are several shapes.
fn message(body: &Value) -> Option<&str> {
    let places = [
        &body["error"]["message"],
        &body["message"],
        &body["detail"],
        &body["error"],
    ];
    places.into_iter().find_map(Value::as_str)
}

fn with_advice(code: Option<&str>, message: &str) -> String {
    match code {
        Some(PLAN_LIMIT) => format!(
            "{message} (The ChatGPT plan is used up for now. See Usage in the settings of ChatGPT.)"
        ),
        _ => message.to_string(),
    }
}

/// A Markdown link for a source supplied by a search provider. Both parts can
/// contain punctuation that would otherwise end the link or start another one.
pub fn citation(url: &str, title: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let title = title.trim();
    let title = if title.is_empty() {
        url.host_str()?
    } else {
        title
    };
    let mut label = String::new();
    for ch in title.chars().take(160) {
        if matches!(
            ch,
            '\\' | '[' | ']' | '*' | '_' | '`' | '<' | '>' | '~' | '|'
        ) {
            label.push('\\');
        }
        label.push(if ch.is_control() { ' ' } else { ch });
    }
    let href = url
        .as_str()
        .replace('(', "%28")
        .replace(')', "%29")
        .replace('\\', "%5C");
    Some(format!("[{label}]({href})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn citations_keep_the_provider_link_inside_markdown() {
        assert_eq!(
            citation("https://example.org/a(b)", "a]\n[b").unwrap(),
            r"[a\] \[b](https://example.org/a%28b%29)"
        );
        assert_eq!(
            citation("https://example.org/", "").unwrap(),
            "[example.org](https://example.org/)"
        );
        assert!(citation("javascript:alert(1)", "bad").is_none());
        assert!(citation("https://user:pass@example.org/", "bad").is_none());
    }
}
