//! A background command in the window: the user sees it, jumps to it and stops it
//! while the agent is idle. The GUI acceptance check of A3 in `plans/execution.md`.

mod common;
#[path = "common/window.rs"]
mod window;

use std::sync::Arc;

use common::{FakeLlm, Step, call, text};
use mh_cli::launch;
use serde_json::json;
use ui_native_api::testing::Screen;
use window::{Test, remote};

fn server_script(port: u16) -> String {
    format!(
        "import socket, time\n\
         s = socket.socket()\n\
         s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n\
         s.bind(('127.0.0.1', {port}))\n\
         s.listen()\n\
         print('ready', flush=True)\n\
         while True:\n\
         \x20   time.sleep(1)\n"
    )
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn port_open(port: u16) -> bool {
    std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
}

#[test]
fn a_background_command_is_stopped_while_the_agent_is_idle() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    std::fs::write(dir.path().join("server.py"), server_script(port)).unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call(
            "start",
            "shell_start",
            json!({"command": "python3 -u server.py", "timeout": 60}),
        )]),
        Step::Reply(vec![text("Started.")]),
    ]);
    // The profile allows background commands.
    let config = dir.path().join("mh/config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("desktop.toml"),
        "[profile]\nextends = \"desktop\"\n[plugin.tool-shell]\nbackground = true\n",
    )
    .unwrap();
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1300.0, 1000.0);

    test.screen.click("Message");
    test.screen.write("Start the server");
    test.screen.press("enter");
    test.screen.click("Approve");
    // Wait for the end of the turn: two calls to the model.
    let requests = llm.requests.clone();
    test.screen.until("the end of the turn", |_| {
        requests.lock().unwrap().len() == 2
    });
    // The work of a finished turn is folded. The user opens it.
    let mut work = String::new();
    test.screen.until("the folded work", |screen| {
        work = screen
            .text()
            .into_iter()
            .find(|text| text.starts_with("Worked for "))
            .unwrap_or_default();
        !work.is_empty()
    });
    test.screen.click(&work);
    test.screen.shows("Tool shell_start, done");
    let mut link = String::new();
    test.screen.until("the job link", |screen| {
        link = screen
            .text()
            .into_iter()
            .find(|text| text.starts_with("Show job "))
            .unwrap_or_default();
        !link.is_empty()
    });
    let id = link.trim_start_matches("Show job ").to_string();
    assert!(!id.is_empty());

    // The user jumps from the tool result to the command in the Tasks panel.
    test.screen.click(&link);
    test.screen.shows("Selected job");
    test.screen.shows("python3 -u server.py");
    test.screen.shows("running");
    let stop = format!("Stop job {id}");
    assert!(test.screen.can_click(&stop), "there is a stop button");

    // Wait until the server listens, then stop it from the window.
    test.screen
        .until("the server to listen", |_| port_open(port));
    test.screen.click(&stop);
    test.screen.shows("ended: stopped");
    test.screen
        .until("the port to be free", |_| !port_open(port));
    assert!(!test.screen.can_click(&stop), "the stop button is gone");
    assert_eq!(
        test.screen
            .text()
            .iter()
            .filter(|text| text.contains("Selected job"))
            .count(),
        1
    );

    // Stopping it did not start another turn.
    std::thread::sleep(std::time::Duration::from_millis(300));
    test.screen.until("nothing new", |_| true);
    assert_eq!(requests.lock().unwrap().len(), 2);
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_background_command_on_a_server_is_stopped_from_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let port = free_port();
    std::fs::write(work.join("server.py"), server_script(port)).unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call(
            "start",
            "shell_start",
            json!({"command": "python3 -u server.py", "timeout": 60}),
        )]),
        Step::Reply(vec![text("Started.")]),
    ]);
    let addr = common::remote::free_addr();
    let mut server = common::remote::rpc_server(root, addr, "agent.service\", \"tools.jobs");
    server.push(Arc::new(approval_default::ApprovalDefault));
    server.push(Arc::new(
        tool_shell::ToolShell::new(root.join("mh/data")).with_background(true),
    ));
    let of = root.to_path_buf();
    let llm_for_server = llm.clone();
    let app = test.wait(async move { common::app(&of, llm_for_server, server).await });
    let (runtime, plugins) = remote(&test, root, addr);
    let runtime = test.wait(mh_cli::launch(runtime, plugins)).unwrap();
    test.screen.resize(1300.0, 1000.0);
    test.screen.shows("New session");

    test.screen.click("Message");
    test.screen.write("Start the server");
    test.screen.press("enter");
    test.screen.click("Approve");
    let requests = llm.requests.clone();
    test.screen.until("the end of the turn", |_| {
        requests.lock().unwrap().len() == 2
    });
    let mut work_row = String::new();
    test.screen.until("the folded work", |screen| {
        work_row = screen
            .text()
            .into_iter()
            .find(|text| text.starts_with("Worked for "))
            .unwrap_or_default();
        !work_row.is_empty()
    });
    test.screen.click(&work_row);
    test.screen.shows("Tool shell_start, done");
    let mut link = String::new();
    test.screen.until("the job link", |screen| {
        link = screen
            .text()
            .into_iter()
            .find(|text| text.starts_with("Show job "))
            .unwrap_or_default();
        !link.is_empty()
    });
    let id = link.trim_start_matches("Show job ").to_string();
    test.screen.click(&link);
    test.screen.shows("Selected job");
    test.screen.shows("running");
    test.screen
        .until("the server to listen", |_| port_open(port));
    let stop = format!("Stop job {id}");
    test.screen.click(&stop);
    test.screen.shows("ended: stopped");
    test.screen
        .until("the port to be free", |_| !port_open(port));
    assert_eq!(requests.lock().unwrap().len(), 2);
    test.wait(async move { runtime.shutdown().await });
    test.wait(async move { app.stop().await });
}
