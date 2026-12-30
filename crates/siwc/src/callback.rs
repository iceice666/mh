//! The small server that gets the answer from the browser.

use std::io;
use std::time::Duration;

use reqwest::Url;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

/// Browsers open connections that they do not use. They must not block the real one.
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const LONGEST_REQUEST: usize = 64 * 1024;

type Fields = Vec<(String, String)>;

/// Waits for the answer with the right `state`. Everything else gets an error page:
/// any program on this machine can send something here.
pub async fn wait(listener: &TcpListener, state: &str) -> io::Result<Fields> {
    loop {
        let (mut socket, _) = listener.accept().await?;
        let target = tokio::time::timeout(READ_TIMEOUT, target(&mut socket)).await;
        let fields = target.ok().flatten().and_then(|target| fields(&target));
        let answer = fields.filter(|fields| {
            let is_state = |(name, value): &(String, String)| name == "state" && value == state;
            fields.iter().any(is_state)
        });
        let (status, text) = match answer {
            Some(_) => (
                "200 OK",
                "mh has the answer. You can close this page and go back to mh.",
            ),
            None => ("404 Not Found", "This is not the answer that mh waits for."),
        };
        let page = format!(
            "HTTP/1.1 {status}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\n\
             referrer-policy: no-referrer\r\nconnection: close\r\n\r\n{text}",
            text.len()
        );
        // The browser can be gone. The answer still counts.
        let _ = tokio::time::timeout(READ_TIMEOUT, socket.write_all(page.as_bytes())).await;
        let _ = socket.shutdown().await;
        if let Some(fields) = answer {
            return Ok(fields);
        }
    }
}

/// The path and query of a GET request.
async fn target(socket: &mut TcpStream) -> Option<String> {
    let mut request = Vec::new();
    while !request.windows(4).any(|end| end == b"\r\n\r\n") {
        let mut part = [0; 4096];
        let n = socket.read(&mut part).await.ok()?;
        if n == 0 || request.len() > LONGEST_REQUEST {
            return None;
        }
        request.extend_from_slice(&part[..n]);
    }
    let request = String::from_utf8(request).ok()?;
    let target = request.strip_prefix("GET ")?.split(' ').next()?;
    Some(target.to_string())
}

fn fields(target: &str) -> Option<Fields> {
    let url = Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    let is_callback = target.starts_with('/') && url.path() == "/auth/callback";
    is_callback.then(|| url.query_pairs().into_owned().collect())
}
