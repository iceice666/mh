use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::{Web, api, auth, events};

const COOKIE: &str = "__Host-mh-device";
const INDEX: &str = include_str!("../../../js/mobile-web/index.html");
const JS: &str = include_str!("../../../js/mobile-web/app.js");
const CSS: &str = include_str!("../../../js/mobile-web/style.css");

pub fn router(web: Web) -> Router {
    let private = Router::new()
        .route("/sessions", get(api::sessions).post(api::create))
        .route("/sessions/{id}", get(api::session))
        .route("/events", get(events::inbox))
        .route("/sessions/{id}/events", get(events::conversation))
        .route("/sessions/{id}/prompt", post(api::prompt))
        .route("/sessions/{id}/respond", post(api::respond))
        .route("/sessions/{id}/answer", post(api::answer))
        .route("/sessions/{id}/cancel", post(api::cancel))
        .route("/projects", get(api::projects))
        .route("/agents", get(api::agents))
        .route("/models", get(api::models))
        .route_layer(middleware::from_fn_with_state(web.clone(), login));
    Router::new()
        .nest("/api/v1", private)
        .route("/api/v1/pair", post(pair))
        .route("/", get(async || axum::response::Html(INDEX)))
        .route(
            "/app.js",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    JS,
                )
            }),
        )
        .route(
            "/style.css",
            get(async || ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], CSS)),
        )
        .layer(middleware::from_fn_with_state(web.clone(), proxy))
        .with_state(web)
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

fn single<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let mut values = headers.get_all(key).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

/// Require the proxy to preserve Host and overwrite X-Forwarded-Proto.
/// Neither header is authentication. No cross-origin reads or CORS preflight.
async fn proxy(State(web): State<Web>, request: Request, next: Next) -> Response {
    let h = request.headers();
    let write = request.method() == Method::POST;
    if single(h, "host") != web.origin.strip_prefix("https://")
        || single(h, "x-forwarded-proto") != Some("https")
        || ((write || h.contains_key(header::ORIGIN))
            && single(h, "origin") != Some(web.origin.as_str()))
        || (write && single(h, "x-mh-request") != Some("1"))
    {
        return error(StatusCode::FORBIDDEN, "請檢查 HTTPS 入口與來源。");
    }
    // Finish bounded request bodies before checking revocation, not the other
    // way around. In particular a stalled upload cannot hold a former grant.
    let mut request = request;
    if write {
        let (parts, body) = request.into_parts();
        let Ok(Ok(bytes)) =
            tokio::time::timeout(Duration::from_secs(20), to_bytes(body, 1024 * 1024)).await
        else {
            return error(StatusCode::PAYLOAD_TOO_LARGE, "請求逾時或超過 1 MiB。");
        };
        request = Request::from_parts(parts, Body::from(bytes));
    }
    let mut response = next.run(request).await;
    if response.status().is_client_error()
        && response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_none_or(|v| v != "application/json")
    {
        response = error(response.status(), "請求格式或路徑錯誤。");
    }
    let h = response.headers_mut();
    for (name, value) in [
        (
            "content-security-policy",
            "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("cache-control", "no-store"),
        ("x-accel-buffering", "no"),
    ] {
        h.insert(name, HeaderValue::from_static(value));
    }
    response
}

#[derive(Clone)]
pub struct Login(pub String);

async fn login(State(web): State<Web>, mut request: Request, next: Next) -> Response {
    let token = single(request.headers(), "cookie").and_then(|line| {
        line.split(';')
            .filter_map(|part| part.trim().split_once('='))
            .find(|(name, _)| *name == COOKIE)
            .map(|(_, value)| value)
    });
    let Some(token) = token.filter(|t| web.devices.valid(t, &web.origin)) else {
        return error(StatusCode::UNAUTHORIZED, "請先配對裝置。");
    };
    let login = Login(token.to_owned());
    request.extensions_mut().insert(login);
    next.run(request).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    code: String,
}
async fn pair(State(web): State<Web>, Json(body): Json<Pair>) -> Response {
    let claim =
        tokio::task::spawn_blocking(move || web.devices.claim(&body.code, &web.origin)).await;
    let Ok(Ok((token, challenge))) = claim else {
        return error(StatusCode::FORBIDDEN, "配對碼無效或已過期。");
    };
    let cookie = format!(
        "{COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={}",
        auth::DEVICE_SECONDS
    );
    (
        [(header::SET_COOKIE, cookie)],
        Json(json!({"challenge":challenge})),
    )
        .into_response()
}
