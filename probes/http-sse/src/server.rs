//! Local test servers. The HTTP/1.1 one is written on a bare socket, so the
//! test decides where each TCP write ends and sees the moment the client
//! closes. The HTTP/2 one uses hyper.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::StreamBody;
use hyper::body::Frame;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Default)]
pub struct Seen {
    /// When the server saw that the client had gone, per request path.
    closed: Arc<Mutex<Vec<(String, Instant)>>>,
    pub connections: Arc<AtomicUsize>,
}

impl Seen {
    fn close(&self, path: &str) {
        self.closed
            .lock()
            .unwrap()
            .push((path.to_string(), Instant::now()));
    }

    /// Waits until the server has seen the client of `path` go away.
    pub async fn closed_at(&self, path: &str, wait: Duration) -> Option<Instant> {
        let deadline = Instant::now() + wait;
        loop {
            if let Some((_, at)) = self
                .closed
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|(p, _)| p == path)
            {
                return Some(*at);
            }
            if Instant::now() > deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

pub enum Step {
    Send(Vec<u8>),
    Sleep(Duration),
    /// One event every 20 ms until the client goes away.
    Tick,
    /// Nothing more, but the connection stays open.
    Stall,
    /// Close the connection without ending the body.
    Abort,
}

pub struct Script {
    pub status: &'static str,
    pub headers: Vec<(&'static str, String)>,
    pub delay_headers: Duration,
    pub steps: Vec<Step>,
}

impl Script {
    pub fn events(steps: Vec<Step>) -> Script {
        Script {
            status: "200 OK",
            headers: vec![("content-type", "text/event-stream".into())],
            delay_headers: Duration::ZERO,
            steps,
        }
    }
}

pub type Routes = Arc<dyn Fn(&str) -> Script + Send + Sync>;

pub fn tick_event(n: usize) -> Vec<u8> {
    format!("event: tick\ndata: {n}\n\n").into_bytes()
}

pub async fn http1(routes: Routes) -> (SocketAddr, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Seen::default();
    tokio::spawn({
        let seen = seen.clone();
        async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                socket.set_nodelay(true).unwrap();
                seen.connections.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(connection(socket, routes.clone(), seen.clone()));
            }
        }
    });
    (addr, seen)
}

/// Waits for `wait`. Returns true when the client closed the connection first.
async fn gone_within(socket: &mut TcpStream, wait: Duration) -> bool {
    let mut byte = [0u8; 1];
    matches!(
        tokio::time::timeout(wait, socket.read(&mut byte)).await,
        Ok(Ok(0)) | Ok(Err(_))
    )
}

async fn connection(mut socket: TcpStream, routes: Routes, seen: Seen) {
    loop {
        // Read one request head. No request here has a body that matters.
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            match socket.read(&mut byte).await {
                Ok(1) => head.push(byte[0]),
                _ => return,
            }
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let path = head.split(' ').nth(1).unwrap_or("/").to_string();
        if let Some(length) = head.to_ascii_lowercase().split("content-length: ").nth(1) {
            let length: usize = length.split("\r\n").next().unwrap().parse().unwrap();
            let mut body = vec![0u8; length];
            if socket.read_exact(&mut body).await.is_err() {
                return;
            }
        }
        let script = routes(&path);
        if gone_within(&mut socket, script.delay_headers).await {
            seen.close(&path);
            return;
        }
        let mut response = format!(
            "HTTP/1.1 {}\r\ntransfer-encoding: chunked\r\n",
            script.status
        );
        for (name, value) in &script.headers {
            response.push_str(&format!("{name}: {value}\r\n"));
        }
        response.push_str("\r\n");
        if socket.write_all(response.as_bytes()).await.is_err() {
            return;
        }
        let chunk =
            |data: &[u8]| [format!("{:x}\r\n", data.len()).as_bytes(), data, b"\r\n"].concat();
        for step in script.steps {
            match step {
                Step::Send(data) => {
                    if socket.write_all(&chunk(&data)).await.is_err() {
                        seen.close(&path);
                        return;
                    }
                }
                Step::Sleep(time) => {
                    if gone_within(&mut socket, time).await {
                        seen.close(&path);
                        return;
                    }
                }
                Step::Tick => {
                    for n in 0.. {
                        if socket.write_all(&chunk(&tick_event(n))).await.is_err()
                            || gone_within(&mut socket, Duration::from_millis(20)).await
                        {
                            seen.close(&path);
                            return;
                        }
                    }
                }
                Step::Stall => {
                    gone_within(&mut socket, Duration::from_secs(3600)).await;
                    seen.close(&path);
                    return;
                }
                Step::Abort => return,
            }
        }
        if socket.write_all(b"0\r\n\r\n").await.is_err() {
            return;
        }
    }
}

/// HTTP/2 without TLS. Serves the same scripts.
pub async fn http2(routes: Routes) -> (SocketAddr, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Seen::default();
    tokio::spawn({
        let seen = seen.clone();
        async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                seen.connections.fetch_add(1, Ordering::SeqCst);
                let (routes, seen) = (routes.clone(), seen.clone());
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(
                        move |request: hyper::Request<hyper::body::Incoming>| {
                            let (routes, seen) = (routes.clone(), seen.clone());
                            async move {
                                Ok::<_, Infallible>(
                                    respond(request.uri().path().to_string(), routes, seen).await,
                                )
                            }
                        },
                    );
                    let _ = hyper::server::conn::http2::Builder::new(
                        hyper_util::rt::TokioExecutor::new(),
                    )
                    .serve_connection(hyper_util::rt::TokioIo::new(socket), service)
                    .await;
                });
            }
        }
    });
    (addr, seen)
}

type Frames = tokio::sync::mpsc::Receiver<Result<Frame<Bytes>, std::io::Error>>;
type Body = StreamBody<
    futures_util::stream::PollFn<
        Box<
            dyn FnMut(
                    &mut std::task::Context<'_>,
                )
                    -> std::task::Poll<Option<Result<Frame<Bytes>, std::io::Error>>>
                + Send,
        >,
    >,
>;

async fn respond(path: String, routes: Routes, seen: Seen) -> hyper::Response<Body> {
    let script = routes(&path);
    tokio::time::sleep(script.delay_headers).await;
    let (tx, mut rx): (_, Frames) = tokio::sync::mpsc::channel(1);
    tokio::spawn(async move {
        // True when the client went away before `wait` was over.
        let gone = |wait: Duration| {
            let tx = tx.clone();
            async move { tokio::time::timeout(wait, tx.closed()).await.is_ok() }
        };
        for step in script.steps {
            match step {
                Step::Send(data) => {
                    if tx.send(Ok(Frame::data(Bytes::from(data)))).await.is_err() {
                        return seen.close(&path);
                    }
                }
                Step::Sleep(time) => {
                    if gone(time).await {
                        return seen.close(&path);
                    }
                }
                Step::Tick => {
                    for n in 0.. {
                        if tx
                            .send(Ok(Frame::data(Bytes::from(tick_event(n)))))
                            .await
                            .is_err()
                            || gone(Duration::from_millis(20)).await
                        {
                            return seen.close(&path);
                        }
                    }
                }
                Step::Stall => {
                    gone(Duration::from_secs(3600)).await;
                    return seen.close(&path);
                }
                Step::Abort => {
                    let _ = tx
                        .send(Err(std::io::Error::other("the server gives up")))
                        .await;
                    return;
                }
            }
        }
    });
    let poll: Box<dyn FnMut(&mut std::task::Context<'_>) -> _ + Send> =
        Box::new(move |cx| rx.poll_recv(cx));
    let mut response = hyper::Response::builder().status(
        script
            .status
            .split(' ')
            .next()
            .unwrap()
            .parse::<u16>()
            .unwrap(),
    );
    for (name, value) in &script.headers {
        response = response.header(*name, value);
    }
    response
        .body(StreamBody::new(futures_util::stream::poll_fn(poll)))
        .unwrap()
}
