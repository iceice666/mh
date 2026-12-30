//! The commands `mh auth ...`: signs in, and moves credentials to another machine.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail, ensure};
use contract_auth::{AccountInfo, AuthError, AuthService, CredentialRecord, HostId, ProviderId};
use mh_core::{Context, Manifest, Plugin, async_trait};
use siwc::Siwc;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

/// Between two tries to give the server the credentials.
const RETRY: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
pub enum Request {
    /// Signs in for this machine.
    Login(ProviderId),
    /// Signs in for another machine, and writes the credentials to a new file.
    Export { host: HostId, file: PathBuf },
    /// Takes the credentials from such a file.
    Import(PathBuf),
    /// Prints the id of this machine.
    HostId,
    /// Signs in for the server that provides `AuthService`, and gives it the
    /// credentials. They are never in a file here.
    Push,
}

impl Request {
    /// Whether the command changes credentials, here or on the server.
    pub fn needs_service(&self) -> bool {
        matches!(self, Self::Login(_) | Self::Import(_) | Self::Push)
    }
}

pub struct CliAuth {
    request: Request,
    siwc: Siwc,
    done: mpsc::UnboundedSender<bool>,
}

impl CliAuth {
    /// `done` gets whether the command did its work.
    pub fn new(request: Request, siwc: Siwc, done: mpsc::UnboundedSender<bool>) -> Self {
        Self {
            request,
            siwc,
            done,
        }
    }
}

#[async_trait]
impl Plugin for CliAuth {
    fn manifest(&self) -> Manifest {
        let manifest = Manifest::new("cli-auth");
        match self.request.needs_service() {
            true => manifest.requires::<dyn AuthService>(),
            false => manifest,
        }
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let auth = match self.request.needs_service() {
            true => Some(ctx.require::<dyn AuthService>()?),
            false => None,
        };
        let (request, siwc) = (self.request.clone(), self.siwc.clone());
        let (done, stop) = (self.done.clone(), ctx.cancel_token());
        ctx.spawn(async move {
            let result = tokio::select! {
                result = run(request, &siwc, auth) => result,
                () = stop.cancelled() => return,
            };
            if let Err(error) = &result {
                note(&format!("error: {error:#}"));
            }
            // Nobody listens when mh is already stopping.
            let _ = done.send(result.is_ok());
        })?;
        Ok(())
    }
}

fn note(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

async fn run(
    request: Request,
    siwc: &Siwc,
    auth: Option<Arc<dyn AuthService>>,
) -> anyhow::Result<()> {
    let auth = || auth.context("this command needs the plugin `auth-siwc`");
    match request {
        Request::Login(provider) => {
            ensure!(
                provider.as_str() == siwc::PROVIDER,
                "only `{}` has a sign-in. `{provider}` needs an API key",
                siwc::PROVIDER
            );
            let auth = auth()?;
            let record = sign_in(siwc, auth.host_id().await?).await?;
            welcome(auth.import(record).await?.email);
        }
        Request::Export { host, file } => {
            // Before the user goes through the sign-in.
            ensure!(
                !file.exists(),
                "the file {} is already there",
                file.display()
            );
            let record = sign_in(siwc, host).await?;
            write(&file, &record)?;
            let file = file.display();
            note(&format!(
                "The credentials are in {file}. Copy the file to the other machine over a \
                 safe connection, run `mh auth import` there, and delete it here."
            ));
        }
        Request::Import(file) => {
            let shown = file.display();
            let text = std::fs::read(&file).with_context(|| format!("cannot read {shown}"))?;
            // The error of serde could quote a token.
            let Ok(record) = serde_json::from_slice::<CredentialRecord>(&text) else {
                bail!("{shown} is not a file from `mh auth export`");
            };
            welcome(auth()?.import(record).await?.email);
            note(&format!(
                "The file {shown} is not needed any more. Delete it."
            ));
        }
        Request::HostId => {
            let _ = writeln!(std::io::stdout(), "{}", siwc.host_id()?);
        }
        Request::Push => {
            let auth = auth()?;
            // First, so that a wrong address is known before the sign-in.
            let host = auth.host_id().await?;
            let record = sign_in(siwc, host).await?;
            welcome(push(&*auth, record).await?.email);
            note("The credentials and this setting belong to the server.");
        }
    }
    Ok(())
}

/// Tries again until the server has the record: without it, the user would have to sign
/// in again. The server knows a record that it already has.
async fn push(auth: &dyn AuthService, record: CredentialRecord) -> Result<AccountInfo, AuthError> {
    let mut is_told = false;
    loop {
        match auth.import(record.clone()).await {
            Err(error @ (AuthError::Transport(_) | AuthError::Internal(_))) => {
                if !std::mem::replace(&mut is_told, true) {
                    note(&format!(
                        "The server does not have the credentials yet: {error}. Trying again. \
                         After Ctrl-C you have to sign in again."
                    ));
                }
                tokio::time::sleep(RETRY).await;
            }
            result => return result,
        }
    }
}

fn welcome(email: Option<String>) {
    let email = email.unwrap_or_else(|| "ChatGPT".to_string());
    // It comes from outside. It must not control the terminal.
    let email: String = email.chars().filter(|c| !c.is_control()).collect();
    note(&format!(
        "Signed in as {email}. To use the ChatGPT plan, a profile needs:\n\n\
         [plugin.llm-core.auth]\nopenai = \"siwc\"\n"
    ));
}

/// The file must be new: with another file, its mode could let others read it.
fn write(file: &Path, record: &CredentialRecord) -> anyhow::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let result = serde_json::to_vec(record).map_err(anyhow::Error::from);
    let result = result.and_then(|text| {
        let mut out = options.open(file)?;
        out.write_all(&text)?;
        Ok(out.sync_all()?)
    });
    result.with_context(|| format!("cannot write {}", file.display()))
}

/// The sign-in in the browser. The user gets the address only when that does not open,
/// so that it is not in the history of every terminal.
async fn sign_in(siwc: &Siwc, host: HostId) -> Result<CredentialRecord, AuthError> {
    let (opened, browser) = oneshot::channel();
    let record = siwc.sign_in(host, |url| {
        let _ = opened.send((open(url), url.to_string()));
    });
    let watch = async {
        if let Ok((started, url)) = browser.await {
            let ended = match started {
                Ok(mut opener) => opener.wait().await,
                Err(error) => Err(error),
            };
            if !ended.is_ok_and(|status| status.success()) {
                note(&format!(
                    "Cannot open a browser. Open this page on this machine:\n{url}"
                ));
            }
        }
        std::future::pending().await
    };
    note("Continue with ChatGPT in the browser. mh waits for 5 minutes.");
    tokio::select! {
        record = record => record,
        never = watch => never,
    }
}

/// Starts the program that shows a page in the browser.
fn open(url: &str) -> std::io::Result<Child> {
    let opener = match cfg!(target_os = "macos") {
        true => "open",
        false => "xdg-open",
    };
    Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Mutex;

    use contract_auth::{Secret, Tokens};

    use super::*;

    fn record() -> CredentialRecord {
        let secret = || Secret::new("t");
        CredentialRecord {
            provider: ProviderId::new("openai"),
            host_id: HostId("h".into()),
            client_id: "c".into(),
            subject: "s".into(),
            email: None,
            signed_in_at: 1,
            tokens: Tokens {
                access: secret(),
                refresh: secret(),
                id: secret(),
                expires_at: 2,
                refresh_at: None,
                scopes: vec![],
            },
        }
    }

    /// Fails with these errors, the last one first, and then works.
    struct Server(Mutex<Vec<AuthError>>);

    #[async_trait]
    impl AuthService for Server {
        async fn host_id(&self) -> Result<HostId, AuthError> {
            unimplemented!()
        }

        async fn import(&self, record: CredentialRecord) -> Result<AccountInfo, AuthError> {
            match self.0.lock().unwrap().pop() {
                Some(error) => Err(error),
                None => Ok(AccountInfo {
                    provider: record.provider,
                    email: None,
                    signed_out: false,
                }),
            }
        }

        async fn status(&self, _: ProviderId) -> Result<Option<AccountInfo>, AuthError> {
            unimplemented!()
        }

        async fn logout(&self, _: ProviderId) -> Result<(), AuthError> {
            unimplemented!()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_push_survives_a_lost_connection() {
        let lost = || AuthError::Transport("lost".into());
        let server = Server(Mutex::new(vec![lost(), lost()]));
        push(&server, record()).await.unwrap();

        let server = Server(Mutex::new(vec![AuthError::Older, lost()]));
        assert_eq!(push(&server, record()).await, Err(AuthError::Older));
    }

    #[test]
    fn an_export_is_private_and_replaces_nothing() {
        let record = record();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("out.json");
        write(&file, &record).unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let back: CredentialRecord =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(back, record);
        assert!(write(&file, &record).is_err());
    }
}
