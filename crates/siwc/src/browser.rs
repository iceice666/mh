//! The part of a sign-in that both the command line and the window need.

use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use contract_auth::{AccountInfo, AuthError, AuthService, CredentialRecord, HostId};
use tokio::process::Command;
use tokio::sync::oneshot;

use crate::Siwc;

/// Between two tries to give a server the credentials.
const RETRY: Duration = Duration::from_secs(2);

type Opened = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

/// Shows a page to the user.
#[derive(Clone)]
pub(crate) struct Browser(Arc<dyn Fn(String) -> Opened + Send + Sync>);

impl fmt::Debug for Browser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Browser")
    }
}

impl Default for Browser {
    fn default() -> Self {
        Self::new(open)
    }
}

impl Browser {
    pub(crate) fn new<F>(open: impl Fn(String) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = io::Result<()>> + Send + 'static,
    {
        Self(Arc::new(move |url| Box::pin(open(url))))
    }
}

/// Starts the program that shows a page in the browser.
async fn open(url: String) -> io::Result<()> {
    let opener = match cfg!(target_os = "macos") {
        true => "open",
        false => "xdg-open",
    };
    let status = Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await?;
    match status.success() {
        true => Ok(()),
        false => Err(io::Error::other(format!("`{opener}` failed"))),
    }
}

impl Siwc {
    /// The sign-in in the browser of this machine. `say` gets texts for the user, and the
    /// address of the page only when the browser does not open, so that it is not
    /// everywhere.
    pub async fn sign_in_with_browser(
        &self,
        host: HostId,
        say: impl Fn(&str),
    ) -> Result<CredentialRecord, AuthError> {
        let (send, page) = oneshot::channel();
        let record = self.sign_in(host, |url| drop(send.send(url.to_string())));
        let show = async {
            if let Ok(url) = page.await
                && self.browser.0(url.clone()).await.is_err()
            {
                say(&format!(
                    "Cannot open a browser. Open this page on this machine:\n{url}"
                ));
            }
            std::future::pending().await
        };
        say("Continue with ChatGPT in the browser. mh waits for 5 minutes.");
        tokio::select! {
            record = record => record,
            never = show => never,
        }
    }
}

/// Gives the credentials to the machine that they are for. It tries again until that has
/// them: without them, the user would have to sign in again. A record that is already
/// there changes nothing.
pub async fn deliver(
    auth: &dyn AuthService,
    record: CredentialRecord,
    say: impl Fn(&str),
) -> Result<AccountInfo, AuthError> {
    let mut is_told = false;
    loop {
        match auth.import(record.clone()).await {
            Err(error @ (AuthError::Transport(_) | AuthError::Internal(_))) => {
                if !std::mem::replace(&mut is_told, true) {
                    say(&format!(
                        "The server does not have the credentials yet: {error}. Trying again. \
                         If you stop mh now, you have to sign in again."
                    ));
                }
                tokio::time::sleep(RETRY).await;
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use contract_auth::{ProviderId, Secret, Tokens};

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
        deliver(&server, record(), |_| ()).await.unwrap();

        let server = Server(Mutex::new(vec![AuthError::Older, lost()]));
        assert_eq!(
            deliver(&server, record(), |_| ()).await,
            Err(AuthError::Older)
        );
    }
}
