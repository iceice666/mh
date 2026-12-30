//! Probe before step 6: can a binary that is not in an app bundle show a notification
//! of the system, and does it learn about a click?
//!
//!   cargo run --manifest-path probes/notify/Cargo.toml -- show
//!   cargo run --manifest-path probes/notify/Cargo.toml -- click 20
//!   PROBE_BUNDLE=com.apple.Terminal cargo run ... -- click 20   (macOS only)
//!   cargo run --manifest-path probes/notify/Cargo.toml -- script     (macOS only)
//!
//! `show` returns at once. `click` waits that many seconds for the user. On Linux both
//! need a notification service on the session bus.

use std::time::{Duration, Instant};

fn show() {
    let start = Instant::now();
    let shown = notify_rust::Notification::new()
        .summary("mh probe")
        .body("A turn is done.")
        .show();
    match shown {
        Ok(_) => println!("show: ok after {:?}", start.elapsed()),
        Err(error) => println!("show: error after {:?}: {error} ({error:?})", start.elapsed()),
    }
}

#[cfg(target_os = "macos")]
fn click(wait: Duration) {
    use mac_notification_sys::{
        Notification, NotificationResponse, get_bundle_identifier_or_default, set_application,
    };

    // The library sends in the name of another app, because this binary has no bundle.
    // PROBE_BUNDLE chooses which one.
    match std::env::var("PROBE_BUNDLE") {
        Ok(bundle) => println!("bundle {bundle}: {:?}", set_application(&bundle)),
        Err(_) => println!("bundle in use: {}", get_bundle_identifier_or_default("mh")),
    }
    let (send, result) = std::sync::mpsc::channel();
    let start = Instant::now();
    std::thread::spawn(move || {
        let response = Notification::new()
            .title("mh probe")
            .message("Click this notification.")
            .wait_for_click(true)
            .send();
        let _ = send.send(response.map(|r| match r {
            NotificationResponse::None => "none".to_string(),
            NotificationResponse::Click => "click".to_string(),
            NotificationResponse::CloseButton(name) => format!("close button {name:?}"),
            NotificationResponse::ActionButton(name) => format!("action button {name:?}"),
            NotificationResponse::Reply(text) => format!("reply {text:?}"),
        }));
    });
    match result.recv_timeout(wait) {
        Ok(Ok(response)) => println!("click: {response} after {:?}", start.elapsed()),
        Ok(Err(error)) => println!("click: error after {:?}: {error}", start.elapsed()),
        Err(_) => println!("click: nothing in {wait:?}; the thread still waits"),
    }
}

#[cfg(not(target_os = "macos"))]
fn click(wait: Duration) {
    let shown = notify_rust::Notification::new()
        .summary("mh probe")
        .body("Click this notification.")
        .action("default", "Open")
        .show();
    let handle = match shown {
        Ok(handle) => handle,
        Err(error) => return println!("click: cannot show: {error}"),
    };
    let (send, result) = std::sync::mpsc::channel();
    let start = Instant::now();
    std::thread::spawn(move || {
        handle.wait_for_action(|action| {
            let _ = send.send(action.to_string());
        });
    });
    match result.recv_timeout(wait) {
        Ok(action) => println!("click: action {action:?} after {:?}", start.elapsed()),
        Err(_) => println!("click: nothing in {wait:?}"),
    }
}

/// What works without any library: the notification belongs to Script Editor.
fn script() {
    let source = r#"display notification "A turn is done." with title "mh probe""#;
    let start = Instant::now();
    let status = std::process::Command::new("osascript").args(["-e", source]).status();
    println!("script: {status:?} after {:?}", start.elapsed());
}

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("show") => show(),
        Some("click") => {
            let seconds = args.next().and_then(|s| s.parse().ok()).unwrap_or(20);
            click(Duration::from_secs(seconds));
        }
        Some("script") => script(),
        _ => println!("usage: probe-notify show | click [seconds] | script"),
    }
}
