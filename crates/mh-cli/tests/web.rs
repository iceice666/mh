//! Web tools in an agent turn. No request leaves the machine.

mod common;

use std::sync::Arc;

use common::{FakeLlm, Step, app, call, key, opts, text};
use contract_agent::{AgentId, Mode, SessionEvent, SessionOpts, TurnOutcome};
use contract_tools::{Effect, ToolFilter};
use serde_json::json;

#[tokio::test(flavor = "multi_thread")]
async fn web_tools_follow_the_agent_filter_and_approval_rules() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("brave-search.key"), "dummy").unwrap();
    let plugins: Vec<Arc<dyn mh_core::Plugin>> = vec![
        Arc::new(tool_web::ToolWeb::new(dir.path().into())),
        Arc::new(approval_default::ApprovalDefault),
        Arc::new(tool_task::ToolTask),
    ];
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![
            call("1", "web_fetch", json!({"url":"http://127.0.0.1/"})),
            call("2", "web_search", json!({"query":" "})),
        ]),
        Step::Reply(vec![text("No results.")]),
        Step::Reply(vec![text("Files only.")]),
    ]);
    let a = app(dir.path(), llm.clone(), plugins).await;
    let tools = a.services.tools.list(&ToolFilter::All);
    for name in ["web_fetch", "web_search"] {
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        assert_eq!(tool.effect, Effect::Any);
    }
    let full = SessionOpts {
        mode: Mode::Full,
        ..opts()
    };
    let session = a.agent.create_session(full, key("s")).await.unwrap();
    let turn = a.prompt(&session, "Search").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    assert!(llm.last_request().allow_web_search);
    let errors: Vec<_> = a
        .log(&session)
        .await
        .into_iter()
        .filter_map(|event| match event {
            SessionEvent::ToolResult { output, .. } if output.is_error => Some(output.content),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 2);
    assert!(errors.iter().any(|e| e.contains("public")));
    assert!(errors.iter().any(|e| e.contains("query")));

    let restricted = SessionOpts::new(AgentId::new("explore"));
    let session = a
        .agent
        .create_session(restricted, key("child"))
        .await
        .unwrap();
    let turn = a.prompt(&session, "Read").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    let request = llm.last_request();
    assert!(!request.allow_web_search);
    assert!(
        !request
            .tools
            .iter()
            .any(|tool| tool.name.starts_with("web_"))
    );
    a.stop().await;
}
