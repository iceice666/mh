//! The background commands from another machine: the remote part of A3 in
//! `plans/execution.md`.

mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::remote::{Proxy, free_addr};
use common::{App, FakeLlm, Step, app, call, input, key, opts, plugin, soon, text};
use contract_agent::{
    AgentService, Answer, Prompted, SessionEvent, SessionId, SessionItem, TurnOutcome, WhenBusy,
};
use contract_remote::ServicesWatch;
use contract_tools::{JobEnd, JobError, JobId, JobState, ShellJobs, TOOLS_JOBS};
use futures_util::StreamExt as _;
use mh_cli::launch;
use mh_core::{Context, Manifest, Plugin, Runtime};
use serde_json::json;
use tokio::sync::{mpsc, watch};

fn rpc_server_with(dir: &Path, addr: SocketAddr, with_jobs: bool) -> Vec<Arc<dyn Plugin>> {
    let export = match with_jobs {
        true => "\"agent.service\", \"tools.jobs\"",
        false => "\"agent.service\"",
    };
    let text = format!(
        "[profile]\nplugins = [\"rpc-server\"]\n[plugin.rpc-server]\nbind = \"{addr}\"\n\
         export = [{export}]\n"
    );
    common::remote::plugins(dir, &text)
}

async fn server(dir: &Path, llm: FakeLlm, addr: SocketAddr, with_jobs: bool) -> App {
    let mut more = rpc_server_with(dir, addr, with_jobs);
    more.push(Arc::new(
        tool_shell::ToolShell::new(dir.join("mh/data")).with_background(true),
    ));
    more.push(Arc::new(approval_default::ApprovalDefault));
    app(dir, llm, more).await
}

struct Captured {
    agent: Arc<dyn AgentService>,
    jobs: Arc<dyn ShellJobs>,
    services: watch::Receiver<Vec<String>>,
}

struct Client {
    runtime: Runtime,
    agent: Arc<dyn AgentService>,
    jobs: Arc<dyn ShellJobs>,
    services: watch::Receiver<Vec<String>>,
}

async fn client(dir: &Path, addr: SocketAddr) -> Client {
    let text = format!(
        "[profile]\nplugins = [\"rpc-client\"]\n[plugin.rpc-client]\nurl = \"ws://{addr}\"\n"
    );
    let mut plugins = common::remote::plugins(&dir.join("client"), &text);
    let captured = Arc::new(Mutex::new(None::<Captured>));
    let manifest = Manifest::new("probe")
        .requires::<dyn AgentService>()
        .requires::<dyn ShellJobs>();
    plugins.push(plugin(manifest, {
        let captured = captured.clone();
        move |ctx: Context| {
            let captured = captured.clone();
            async move {
                let (answer, mut answers) = mpsc::unbounded_channel();
                ctx.emit(ServicesWatch { answer }).await;
                let services = answers.try_recv().expect("rpc-client answers the services");
                *captured.lock().unwrap() = Some(Captured {
                    agent: ctx.require::<dyn AgentService>()?,
                    jobs: ctx.require::<dyn ShellJobs>()?,
                    services,
                });
                Ok(())
            }
        }
    }));
    let runtime = launch(Runtime::new(), plugins).await.unwrap();
    let captured = captured.lock().unwrap().take().unwrap();
    Client {
        runtime,
        agent: captured.agent,
        jobs: captured.jobs,
        services: captured.services,
    }
}

async fn prompt_with_approvals(a: &App, session: &SessionId, prompt: &str) -> TurnOutcome {
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    soon(async {
        loop {
            if let Some(SessionItem::Snapshot(_)) = events.next().await {
                return;
            }
        }
    })
    .await;
    let turn = a
        .agent
        .prompt(
            session.clone(),
            input(prompt),
            key(prompt),
            WhenBusy::Reject,
        )
        .await
        .unwrap();
    let Prompted::Turn(turn) = turn else {
        panic!("no turn");
    };
    soon(async {
        loop {
            let SessionItem::Durable { event, .. } = events.next().await.unwrap() else {
                continue;
            };
            match event {
                SessionEvent::ApprovalRequested { approval, .. } => {
                    a.agent
                        .respond(session.clone(), approval, Answer::approve())
                        .await
                        .unwrap();
                }
                SessionEvent::TurnEnded {
                    turn: ended,
                    outcome,
                    ..
                } if ended == turn => return outcome,
                _ => {}
            }
        }
    })
    .await
}

async fn last_job_id(a: &App, session: &SessionId) -> JobId {
    // The log is read through the server's own service.
    let log = a.log(session).await;
    let result = log
        .iter()
        .rev()
        .find_map(|event| match event {
            SessionEvent::ToolResult { output, .. } if output.content.starts_with("job ") => {
                Some(output.content.clone())
            }
            _ => None,
        })
        .expect("a job id in the log");
    let id = result
        .strip_prefix("job ")
        .and_then(|rest| rest.split_once(':'))
        .map(|(id, _)| id.to_string())
        .unwrap();
    JobId::new(id)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_goes_on_over_a_cut_and_two_clients_stop_it_once() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let addr = free_addr();
    let app = server(dir.path(), llm.clone(), addr, true).await;
    let proxy = Proxy::start(addr).await;
    let client = client(dir.path(), proxy.addr).await;
    let session = client.agent.create_session(opts(), key("s")).await.unwrap();
    // The capability is offered by the server of now.
    assert!(
        client
            .services
            .borrow()
            .iter()
            .any(|name| name == TOOLS_JOBS),
        "{:?}",
        *client.services.borrow()
    );

    llm.push([
        Step::Reply(vec![call(
            "start",
            "shell_start",
            json!({"command": "printf a; sleep 1; printf b; sleep 60", "timeout": 60}),
        )]),
        Step::Reply(vec![text("Started.")]),
    ]);
    assert_eq!(
        prompt_with_approvals(&app, &session, "Start it").await,
        TurnOutcome::Completed
    );
    let id = last_job_id(&app, &session).await;

    // The client sees the job, its output and can subscribe to it.
    let listed = client.jobs.list(session.clone()).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
    assert_eq!(listed[0].state, JobState::Running);
    let read = client
        .jobs
        .read(session.clone(), id.clone(), 0)
        .await
        .unwrap();
    assert!(read.text.contains('a'), "{:?}", read.text);
    let cursor = read.next;
    let mut watch = client.jobs.watch(session.clone()).await.unwrap();
    let first = watch.next().await.unwrap();
    assert!(
        matches!(first, contract_tools::JobsItem::Snapshot(ref jobs) if jobs.iter().any(|job| job.id == id))
    );

    // The connection is cut. The command goes on on the server.
    proxy.cut();
    soon(async {
        loop {
            if client.jobs.list(session.clone()).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        client
            .services
            .borrow()
            .iter()
            .all(|name| name != TOOLS_JOBS),
        "the services of a lost connection are gone"
    );
    let read = client.jobs.read(session.clone(), id.clone(), cursor).await;
    assert!(matches!(read, Err(JobError::Transport(_))), "{read:?}");
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // It comes back. The list first, then the output from the old cursor.
    proxy.restore();
    let listed = soon(async {
        loop {
            match client.jobs.list(session.clone()).await {
                Ok(listed) => return listed,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await;
    soon(async {
        loop {
            if client
                .services
                .borrow()
                .iter()
                .any(|name| name == TOOLS_JOBS)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let job = listed.iter().find(|job| job.id == id).unwrap();
    assert_eq!(job.state, JobState::Running);
    let read = client
        .jobs
        .read(session.clone(), id.clone(), cursor)
        .await
        .unwrap();
    assert!(
        read.text.contains('b'),
        "the output while away: {:?}",
        read.text
    );
    assert!(
        !read.text.contains('a'),
        "what was read came again: {:?}",
        read.text
    );
    let new_cursor = read.next;
    // The watch starts again with a snapshot of the list.
    let snapshot = soon(async {
        loop {
            match watch.next().await {
                Some(contract_tools::JobsItem::Snapshot(jobs)) => break jobs,
                Some(_) => {}
                None => panic!("the watch ended"),
            }
        }
    })
    .await;
    assert!(snapshot.iter().any(|job| job.id == id));

    // Two clients stop it at the same time. There is one end.
    let second = client_again(dir.path(), proxy.addr).await;
    let (one, two) = tokio::join!(
        client.jobs.stop(session.clone(), id.clone()),
        second.jobs.stop(session.clone(), id.clone()),
    );
    let one = one.unwrap();
    let two = two.unwrap();
    assert_eq!(one.end, Some(JobEnd::Stopped));
    assert_eq!(two.end, Some(JobEnd::Stopped));
    assert_eq!(one.ended_at, two.ended_at);
    let again = client.jobs.stop(session.clone(), id.clone()).await.unwrap();
    assert_eq!(again, one);
    let read = client
        .jobs
        .read(session.clone(), id.clone(), new_cursor)
        .await
        .unwrap();
    assert_eq!(read.state, JobState::Ended);
    assert_eq!(read.end, Some(JobEnd::Stopped));

    second.runtime.shutdown().await;
    client.runtime.shutdown().await;
    app.stop().await;
}

/// A second client, for the race of two stops.
async fn client_again(dir: &Path, addr: SocketAddr) -> Client {
    // Its own directory, with the same token.
    let other = dir.join("client2");
    std::fs::create_dir_all(other.join("config")).unwrap();
    std::fs::copy(dir.join("client/config/token"), other.join("config/token")).unwrap();
    let text = format!(
        "[profile]\nplugins = [\"rpc-client\"]\n[plugin.rpc-client]\nurl = \"ws://{addr}\"\n"
    );
    let mut plugins = common::remote::plugins(&other, &text);
    let captured = Arc::new(Mutex::new(None::<Captured>));
    let manifest = Manifest::new("probe")
        .requires::<dyn AgentService>()
        .requires::<dyn ShellJobs>();
    plugins.push(plugin(manifest, {
        let captured = captured.clone();
        move |ctx: Context| {
            let captured = captured.clone();
            async move {
                *captured.lock().unwrap() = Some(Captured {
                    agent: ctx.require::<dyn AgentService>()?,
                    jobs: ctx.require::<dyn ShellJobs>()?,
                    services: watch::channel(Vec::new()).1,
                });
                Ok(())
            }
        }
    }));
    let runtime = launch(Runtime::new(), plugins).await.unwrap();
    let captured = captured.lock().unwrap().take().unwrap();
    Client {
        runtime,
        agent: captured.agent,
        jobs: captured.jobs,
        services: captured.services,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_the_export_offers_no_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let app = server(dir.path(), FakeLlm::default(), addr, false).await;
    let proxy = Proxy::start(addr).await;
    let client = client(dir.path(), proxy.addr).await;
    let session = client.agent.create_session(opts(), key("s")).await.unwrap();
    assert!(
        !client
            .services
            .borrow()
            .iter()
            .any(|name| name == TOOLS_JOBS),
        "{:?}",
        *client.services.borrow()
    );
    let not_exported = JobError::NotExported(TOOLS_JOBS.to_string());
    assert_eq!(
        client.jobs.list(session.clone()).await,
        Err(not_exported.clone())
    );
    assert_eq!(
        client.jobs.stop(session.clone(), JobId::new("x")).await,
        Err(not_exported.clone())
    );
    assert_eq!(
        client.jobs.read(session.clone(), JobId::new("x"), 0).await,
        Err(not_exported.clone())
    );
    let watch = client.jobs.watch(session).await;
    assert_eq!(watch.err(), Some(not_exported));
    client.runtime.shutdown().await;
    app.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_ends_while_away_is_seen_ended() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let addr = free_addr();
    let app = server(dir.path(), llm.clone(), addr, true).await;
    let proxy = Proxy::start(addr).await;
    let client = client(dir.path(), proxy.addr).await;
    let session = client.agent.create_session(opts(), key("s")).await.unwrap();
    llm.push([
        Step::Reply(vec![call(
            "start",
            "shell_start",
            json!({"command": "printf a; sleep 2; printf b", "timeout": 10}),
        )]),
        Step::Reply(vec![text("Started.")]),
    ]);
    assert_eq!(
        prompt_with_approvals(&app, &session, "Start it").await,
        TurnOutcome::Completed
    );
    let id = last_job_id(&app, &session).await;
    let mut watch = client.jobs.watch(session.clone()).await.unwrap();
    let first = watch.next().await.unwrap();
    assert!(matches!(first, contract_tools::JobsItem::Snapshot(_)));
    let read = soon(async {
        loop {
            let read = client
                .jobs
                .read(session.clone(), id.clone(), 0)
                .await
                .unwrap();
            if read.text.contains('a') {
                return read;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let cursor = read.next;

    proxy.cut();
    soon(async {
        loop {
            if client.jobs.list(session.clone()).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    // The command ends while nobody is connected.
    tokio::time::sleep(Duration::from_millis(2600)).await;
    proxy.restore();
    let listed = soon(async {
        loop {
            match client.jobs.list(session.clone()).await {
                Ok(listed) => return listed,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await;
    let job = listed.iter().find(|job| job.id == id).unwrap();
    assert_eq!(job.state, JobState::Ended);
    assert_eq!(job.end, Some(JobEnd::Exited));
    let read = client
        .jobs
        .read(session.clone(), id.clone(), cursor)
        .await
        .unwrap();
    assert!(read.text.contains('b'), "{:?}", read.text);
    assert_eq!(read.state, JobState::Ended);
    assert_eq!(read.end, Some(JobEnd::Exited));
    // The watch that started again has the end in its snapshot.
    let snapshot = soon(async {
        loop {
            match watch.next().await {
                Some(contract_tools::JobsItem::Snapshot(jobs)) => break jobs,
                Some(_) => {}
                None => panic!("the watch ended"),
            }
        }
    })
    .await;
    let job = snapshot.iter().find(|job| job.id == id).unwrap();
    assert_eq!(job.end, Some(JobEnd::Exited));
    client.runtime.shutdown().await;
    app.stop().await;
}
