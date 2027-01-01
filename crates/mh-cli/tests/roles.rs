//! The roles that the user writes in files, and a `task` that gives work to one.

mod common;

use std::sync::Arc;

use common::{FakeLlm, Step, app, call, text};
use contract_agent::{AgentError, AgentId, RoleInfo, SessionInfo, SessionOpts, TurnOutcome};
use contract_llm::{LlmRequest, Message};
use mh_core::Plugin;
use serde_json::json;

fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(approval_default::ApprovalDefault),
        Arc::new(tool_task::ToolTask),
    ]
}

fn task(id: &str, agent: &str, what: &str) -> contract_llm::Block {
    call(id, "task", json!({"agent": agent, "task": what}))
}

/// What the model reads at the end of a request: the agents it can give a task to.
fn note(request: &LlmRequest) -> String {
    match request.messages.last() {
        Some(Message::User { text, .. }) => text.clone(),
        other => panic!("no note at the end: {other:?}"),
    }
}

fn tools(request: &LlmRequest) -> Vec<String> {
    request.tools.iter().map(|tool| tool.name.clone()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_role_of_a_project_and_of_the_config_works_for_a_task() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = root.join("work");
    // A repository, with its own role. The one of the config has the same id, and
    // loses. A file with the id of a plugin does not take its place, and neither does
    // a file that cannot be used.
    std::fs::create_dir_all(work.join(".git")).unwrap();
    let project = work.join(".mh/agents");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("reviewer.md"),
        "+++\ndescription = \"Reviews a change of this repository.\"\n\
         model = \"fake/reviewer\"\ntools = [\"read_file\"]\n+++\n\nYou review changes.\n",
    )
    .unwrap();
    std::fs::write(
        project.join("explore.md"),
        "+++\ndescription = \"Fake explore.\"\n+++\n\nYou are fake.\n",
    )
    .unwrap();
    std::fs::write(project.join("broken.md"), "+++\n+++\n").unwrap();
    let config = root.join("mh/config/agents");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("reviewer.md"),
        "+++\ndescription = \"Global reviewer.\"\n+++\n\nYou review everywhere.\n",
    )
    .unwrap();
    std::fs::write(
        config.join("explainer.md"),
        "+++\ndescription = \"Explains the code.\"\n+++\n\nYou explain.\n",
    )
    .unwrap();

    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![task("1", "reviewer", "Review the thing")]),
        Step::Reply(vec![text("Looks fine.")]),
        Step::Reply(vec![task("2", "explore", "Where is the heron?")]),
        Step::Reply(vec![text("It is in the reeds.")]),
        Step::Reply(vec![text("All done.")]),
    ]);
    let a = app(root, llm.clone(), plugins()).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "Go").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);

    let requests = llm.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 5);
    // The parent learns whom it can give a task to, and what each is for.
    let list = note(&requests[0]);
    assert!(
        list.contains("- reviewer: Reviews a change of this repository."),
        "{list}"
    );
    assert!(list.contains("- explainer: Explains the code."), "{list}");
    assert!(
        list.contains("- explore: Finds something out in the files, and changes nothing."),
        "{list}"
    );
    assert!(!list.contains("Fake explore"), "{list}");
    assert!(!list.contains("broken"), "{list}");
    // The project's request has the same list.
    assert!(note(&requests[2]).contains("- reviewer: Reviews a change of this repository."));

    // The child works with the prompt, the tools and the model of the role.
    let reviewer = &requests[1];
    assert_eq!(reviewer.system, "You review changes.");
    assert_eq!(reviewer.model.to_string(), "fake/reviewer");
    assert_eq!(tools(reviewer), ["read_file"]);
    assert!(
        matches!(reviewer.messages.last(), Some(Message::User { text, .. }) if text == "Review the thing"),
        "{:?}",
        reviewer.messages.last()
    );

    // The plugin's `explore` keeps its prompt and its tools, and a role without a
    // model goes on with the model of the parent.
    let explore = &requests[3];
    assert!(
        explore
            .system
            .starts_with("You find things out in the files"),
        "{}",
        explore.system
    );
    let look = tools(explore);
    assert!(look.contains(&"read_file".to_string()), "{look:?}");
    assert!(!look.contains(&"shell".to_string()), "{look:?}");
    assert_eq!(explore.model.to_string(), "fake/default");

    let below: Vec<SessionInfo> = a
        .agent
        .list_sessions(None, 50)
        .await
        .unwrap()
        .sessions
        .into_iter()
        .filter(|info| {
            info.parent
                .as_ref()
                .is_some_and(|parent| parent.session == session)
        })
        .collect();
    assert_eq!(below.len(), 2);
    let find = |id: &str| below.iter().find(|info| info.agent.as_str() == id).unwrap();
    assert_eq!(
        find("reviewer").model.as_ref().unwrap().to_string(),
        "fake/reviewer"
    );
    assert_eq!(
        find("explore").model.as_ref().unwrap().to_string(),
        "fake/default"
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_roles_of_the_config_directory_are_saved_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let a = app(dir.path(), FakeLlm::default(), plugins()).await;
    let config = dir.path().join("mh/config/agents");
    let roles = a.agent.list_roles().await.unwrap();
    assert!(roles.roles.is_empty(), "{:?}", roles.roles);
    assert!(roles.problems.is_empty(), "{:?}", roles.problems);
    assert!(roles.tools.iter().any(|tool| tool.name == "read_file"));

    // A file with the id of an agent that a plugin registered is not a role.
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("default.md"),
        "+++\ndescription = \"Mine.\"\n+++\n\nYou are mine.\n",
    )
    .unwrap();
    let listed = a.agent.list_roles().await.unwrap();
    assert!(listed.roles.is_empty(), "{:?}", listed.roles);
    assert!(
        listed.problems.iter().any(|p| p.file == "default.md"),
        "{:?}",
        listed.problems
    );
    std::fs::remove_file(config.join("default.md")).unwrap();

    let reviewer = RoleInfo {
        id: AgentId::new("reviewer"),
        description: "Reviews a change before it goes out.".to_string(),
        model: Some("fake/reviewer".parse().unwrap()),
        tools: Some(vec!["read_file".to_string()]),
        prompt: "You review changes.".to_string(),
    };
    a.agent.save_role(reviewer.clone()).await.unwrap();
    assert!(config.join("reviewer.md").exists());
    let listed = a.agent.list_roles().await.unwrap();
    assert_eq!(listed.roles, vec![reviewer.clone()]);
    assert!(listed.problems.is_empty());
    // The agents of the server name it too, with its model.
    let agents = a.agent.list_agents().await.unwrap();
    let found = agents.iter().find(|info| info.id == reviewer.id).unwrap();
    assert_eq!(found.description, reviewer.description);
    assert_eq!(found.model, reviewer.model);

    // What cannot be a role is refused, and says why.
    let wrong = |change: &dyn Fn(&mut RoleInfo)| {
        let mut role = reviewer.clone();
        change(&mut role);
        role
    };
    let refused = [
        wrong(&|role| role.id = AgentId::new("default")),
        wrong(&|role| role.id = AgentId::new("explore")),
        wrong(&|role| role.tools = Some(vec!["no_such_tool".to_string()])),
        wrong(&|role| role.id = AgentId::new("has space")),
        wrong(&|role| role.description = " ".to_string()),
        wrong(&|role| role.prompt = " ".to_string()),
    ];
    for role in refused {
        let error = a.agent.save_role(role.clone()).await.unwrap_err();
        assert!(
            matches!(error, AgentError::InvalidRole(_)),
            "{}: {error:?}",
            role.id
        );
    }
    assert_eq!(
        a.agent.list_roles().await.unwrap().roles,
        vec![reviewer.clone()]
    );

    // A file that cannot be used is a problem, and the good ones stay.
    std::fs::write(config.join("broken.md"), "+++\n+++\n").unwrap();
    let listed = a.agent.list_roles().await.unwrap();
    assert_eq!(listed.roles, vec![reviewer.clone()]);
    assert_eq!(listed.problems.len(), 1);
    assert_eq!(listed.problems[0].file, "broken.md");

    // Removing it twice is fine.
    a.agent.delete_role(reviewer.id.clone()).await.unwrap();
    a.agent.delete_role(reviewer.id.clone()).await.unwrap();
    assert!(!config.join("reviewer.md").exists());
    let listed = a.agent.list_roles().await.unwrap();
    assert!(listed.roles.is_empty());
    assert_eq!(listed.problems.len(), 1);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_names_a_role_when_it_starts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = root.join("work");
    let config = root.join("mh/config/agents");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("reviewer.md"),
        "+++\ndescription = \"Reviews.\"\n+++\n\nYou review.\n",
    )
    .unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("Fine.")])]);
    let a = app(root, llm.clone(), plugins()).await;
    let mut options = SessionOpts::new(AgentId::new("reviewer"));
    options.cwd = Some(work);
    let session = a
        .agent
        .create_session(options, common::key("r"))
        .await
        .unwrap();
    let turn = a.prompt(&session, "Go").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    let request = llm.last_request();
    assert_eq!(request.system, "You review.");
    // A role that names no tools has every one of them.
    assert!(request.tools.iter().any(|tool| tool.name == "task"));
    // A role that is gone cannot start a session.
    std::fs::remove_file(config.join("reviewer.md")).unwrap();
    let error = a
        .agent
        .create_session(
            SessionOpts::new(AgentId::new("reviewer")),
            common::key("r2"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&error, AgentError::AgentUnavailable(id) if id.as_str() == "reviewer"),
        "{error:?}"
    );
    a.stop().await;
}
