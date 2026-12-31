use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use contract_ui::{DataContribution, UiShell};
use gpui::{App, AsyncApp};
use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;
use objc2_foundation::NSString;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

type Counts = watch::Receiver<(usize, usize)>;

enum Action {
    Capture,
    Inbox,
}

/// AppKit requires its dock tile on the main thread.
fn badge(waiting: usize) {
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let dock = NSApplication::sharedApplication(main).dockTile();
    let label = (waiting > 0).then(|| NSString::from_str(&waiting.to_string()));
    dock.setBadgeLabel(label.as_deref());
}

pub(crate) fn start(
    ctx: &mh_core::Context,
    shell: Arc<dyn UiShell>,
    mut counts: Counts,
    cx: &mut App,
) {
    let Some(app) = ui_native_api::app_bundle().filter(|_| !cx.is_test()) else {
        return;
    };
    let path = app.join("Contents/MacOS/mh-island");
    let stop = ctx.cancel_token();
    if path.is_file() {
        let update = counts.clone();
        let (send, mut commands) = mpsc::channel(8);
        let quit = ctx.cancel_token();
        let task = ctx.spawn(async move {
            tokio::select! {
                () = quit.cancelled() => {}
                result = listen(path, update, send) => if let Err(error) = result {
                    tracing::warn!(%error, "the menu bar helper stopped");
                }
            }
        });
        if task.is_ok() {
            cx.spawn(async move |cx: &mut AsyncApp| {
                while let Some(action) = commands.recv().await {
                    cx.update(|cx| open(action, shell.as_ref(), cx));
                }
            })
            .detach();
        }
    }

    cx.spawn(async move |_: &mut AsyncApp| {
        loop {
            let (waiting, _) = *counts.borrow_and_update();
            badge(waiting);
            tokio::select! {
                () = stop.cancelled() => break,
                next = counts.changed() => if next.is_err() { break; }
            }
        }
        badge(0);
    })
    .detach();
}

fn open(action: Action, shell: &dyn UiShell, cx: &mut App) {
    cx.activate(true);
    if let Some(window) = cx.windows().first() {
        let _ = window.update(cx, |_, window, _| window.activate_window());
    }
    match action {
        Action::Capture => shell.show_session(None),
        Action::Inbox => {
            // Use the same command as the palette so this selects Needs You even
            // if another page such as Snoozed is already in front.
            let commands = shell.commands();
            let list = commands.borrow();
            if let Some(command) = list.iter().find(|entry| {
                entry.plugin == "ui-inbox"
                    && matches!(&entry.item, DataContribution::Command(command)
                        if command.action.id == "inbox.show")
            }) {
                shell.run_command(&command.id);
            }
        }
    }
}

/// Only two fixed actions can come back from clicks or the registered shortcut.
/// A closed pipe also ends the helper if mh crashes. Dropping the task at plugin
/// shutdown closes the pipes and stops the child.
async fn listen(path: PathBuf, mut counts: Counts, send: mpsc::Sender<Action>) -> io::Result<()> {
    let mut child = Command::new(path)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut output = child.stdin.take().expect("stdin is piped");
    let mut input = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
    loop {
        let (waiting, running) = *counts.borrow_and_update();
        output
            .write_all(format!("{waiting} {running}\n").as_bytes())
            .await?;
        loop {
            tokio::select! {
                update = counts.changed() => {
                    if update.is_err() {
                        return Ok(());
                    }
                    break;
                }
                line = input.next_line() => {
                    let action = match line?.as_deref() {
                        Some("inbox") => Action::Inbox,
                        Some("capture") => Action::Capture,
                        Some(_) => continue,
                        None => return Ok(()),
                    };
                    if send.send(action).await.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }
}
