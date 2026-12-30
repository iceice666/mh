//! Two sides, and a connection between them that can be cut.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use mh_cli::{BUILT_IN_PROFILES, Host, Table, build};
use mh_core::{Plugin, Runtime};
use mh_profile::{Paths, Profiles};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

pub const TOKEN: &str = "the-token-of-the-test";

/// The network between the two sides.
pub struct Proxy {
    pub addr: SocketAddr,
    state: Arc<Mutex<CancellationToken>>,
    /// Loses everything that the server says.
    pub is_deaf: Arc<AtomicBool>,
}

impl Proxy {
    pub async fn start(server: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = Self {
            addr: listener.local_addr().unwrap(),
            state: Arc::default(),
            is_deaf: Arc::default(),
        };
        let (state, is_deaf) = (proxy.state.clone(), proxy.is_deaf.clone());
        tokio::spawn(async move {
            loop {
                let (client, _) = listener.accept().await.unwrap();
                let cut = state.lock().unwrap().clone();
                if cut.is_cancelled() {
                    continue;
                }
                let is_deaf = is_deaf.clone();
                tokio::spawn(async move {
                    let Ok(server) = TcpStream::connect(server).await else {
                        return;
                    };
                    let (mut from_client, mut to_client) = client.into_split();
                    let (mut from_server, mut to_server) = server.into_split();
                    let down = async {
                        let mut buf = vec![0; 64 * 1024];
                        loop {
                            let n = from_server.read(&mut buf).await.unwrap_or(0);
                            if n == 0 {
                                return;
                            }
                            if !is_deaf.load(Ordering::SeqCst)
                                && to_client.write_all(&buf[..n]).await.is_err()
                            {
                                return;
                            }
                        }
                    };
                    tokio::select! {
                        () = down => {}
                        _ = tokio::io::copy(&mut from_client, &mut to_server) => {}
                        () = cut.cancelled() => {}
                    }
                });
            }
        });
        proxy
    }

    pub fn cut(&self) {
        self.state.lock().unwrap().cancel();
    }

    pub fn restore(&self) {
        self.is_deaf.store(false, Ordering::SeqCst);
        *self.state.lock().unwrap() = CancellationToken::new();
    }
}

/// The plugins of a profile in `dir`, which also gets the token.
pub fn plugins(dir: &Path, text: &str) -> Vec<Arc<dyn Plugin>> {
    let paths = Paths::under(dir);
    std::fs::create_dir_all(&paths.config).unwrap();
    std::fs::write(paths.config.join("token"), format!("{TOKEN}\n")).unwrap();
    std::fs::write(paths.config.join("test.toml"), text).unwrap();
    let profiles = Profiles {
        builtin: BUILT_IN_PROFILES,
        dir: paths.config.clone(),
    };
    let profile = profiles.read("test").unwrap();
    let host = Host::new(paths, dir.to_path_buf(), Runtime::new());
    build(&Table::built_in(), &profile, &host, |_| true).unwrap()
}

pub fn rpc_server(dir: &Path, addr: SocketAddr, export: &str) -> Vec<Arc<dyn Plugin>> {
    let text = format!(
        "[profile]\nplugins = [\"rpc-server\"]\n[plugin.rpc-server]\nbind = \"{addr}\"\n\
         export = [\"{export}\"]\n"
    );
    plugins(&dir.join("server"), &text)
}

pub fn free_addr() -> SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap()
}
