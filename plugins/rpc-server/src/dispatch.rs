use std::net::IpAddr;

use contract_agent::{AGENT_SERVICE, AgentError, AgentService};
use contract_auth::{AUTH_SERVICE, AuthError, AuthService};
use contract_terminal::TERMINAL_SERVICE;
use contract_tools::TOOLS_JOBS;
use contract_ui::{UI_FEED, UiFeed};
use contract_workspace::WORKSPACE_SERVICE;
use rpc_protocol::{
    Method, Request, Served, UNSUBSCRIBE, WireError, agent, auth, code, jobs, terminal, ui,
    workspace,
};
use serde_json::{Value, json};

use crate::connection::{Client, Server};

/// Reads the parameters and calls the method.
async fn call<M: Method, F>(params: Value, run: impl FnOnce(M) -> F) -> Result<M::Output, WireError>
where
    F: Future<Output = Result<M::Output, M::Error>>,
{
    run(read(params)?)
        .await
        .map_err(|error| WireError::from_error(&error))
}

use rpc_protocol::params as read;

fn unknown(method: &str) -> WireError {
    WireError::new(
        code::UNKNOWN_METHOD,
        format!("there is no method `{method}`"),
    )
}

impl Server {
    pub async fn dispatch(&self, client: &Client, request: Request) {
        let Request { id, method, params } = request;
        let params = match params {
            Value::Null => json!({}),
            params => params,
        };
        if method == UNSUBSCRIBE {
            if let Some(sub) = params["sub"].as_u64() {
                client.unsubscribe(sub);
            }
            return client.reply(id, Ok(())).await;
        }
        let service = method.rsplit_once('.').map_or("", |(service, _)| service);
        // These two are written by a macro from the list of their methods.
        let served = match (service, &self.workspace, &self.terminal, &self.jobs) {
            (WORKSPACE_SERVICE, Some(to), _, _) => {
                Some(workspace::serve(&**to, &method, params.clone()).await)
            }
            (TERMINAL_SERVICE, _, Some(to), _) => {
                Some(terminal::serve(&**to, &method, params.clone()).await)
            }
            (TOOLS_JOBS, _, _, Some(to)) => Some(jobs::serve(&**to, &method, params.clone()).await),
            _ => None,
        };
        match served {
            Some(Served::Reply(result)) => return client.reply(id, result).await,
            Some(Served::Stream(items)) => return client.follow(id, items).await,
            Some(Served::Unknown) => return client.fail(id, unknown(&method)).await,
            None => {}
        }
        match (service, &self.agent, &self.auth, &self.ui) {
            (AGENT_SERVICE, Some(agent), ..) => {
                // A key is a secret like a credential, so the same rule holds.
                let may_set_key = self.allow_remote_import || is_local(client.peer.ip());
                agent_method(&**agent, client, id, &method, params, may_set_key).await;
            }
            (UI_FEED, .., Some(ui)) => ui_method(&**ui, client, id, &method, params).await,
            (AUTH_SERVICE, _, Some(auth), _) => {
                let may_import = self.allow_remote_import || is_local(client.peer.ip());
                auth_method(&**auth, client, id, &method, params, may_import).await;
            }
            _ => client.fail(id, WireError::not_exported(service)).await,
        }
    }
}

/// An SSH tunnel ends at this machine too.
fn is_local(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

async fn agent_method(
    to: &dyn AgentService,
    client: &Client,
    id: u64,
    method: &str,
    params: Value,
    may_set_key: bool,
) {
    use agent::{
        AnswerQuestion, Cancel, Compact, CreateSession, DeleteRole, DeleteSession, ForkSession,
        ListAgents, ListDirectories, ListModels, ListProviders, ListRoles, ListRules, ListSessions,
        Prompt, RemoveRule, RenameSession, Respond, SaveRole, Search, SetApiKey, SetArchived,
        SetMode, SetModel, Subscribe, Unqueue, WatchSessions,
    };
    match method {
        ListAgents::NAME => {
            let result = call(params, |ListAgents {}| to.list_agents()).await;
            client.reply(id, result).await;
        }
        ListModels::NAME => {
            let result = call(params, |ListModels {}| to.list_models()).await;
            client.reply(id, result).await;
        }
        CreateSession::NAME => {
            let run = |p: CreateSession| to.create_session(p.opts, p.key);
            client.reply(id, call(params, run).await).await;
        }
        ListDirectories::NAME => {
            let result = call(params, |p: ListDirectories| to.list_directories(p.path)).await;
            client.reply(id, result).await;
        }
        ListSessions::NAME => {
            let run = |p: ListSessions| to.list_sessions(p.after, p.limit);
            client.reply(id, call(params, run).await).await;
        }
        SetModel::NAME => {
            let run = |p: SetModel| to.set_model(p.session, p.model, p.effort);
            client.reply(id, call(params, run).await).await;
        }
        SetMode::NAME => {
            let run = |p: SetMode| to.set_mode(p.session, p.mode);
            client.reply(id, call(params, run).await).await;
        }
        Prompt::NAME => {
            let run = |p: Prompt| to.prompt(p.session, p.input, p.key, p.busy);
            client.reply(id, call(params, run).await).await;
        }
        Unqueue::NAME => {
            let run = |p: Unqueue| to.unqueue(p.session, p.queued);
            client.reply(id, call(params, run).await).await;
        }
        RenameSession::NAME => {
            let run = |p: RenameSession| to.rename_session(p.session, p.title);
            client.reply(id, call(params, run).await).await;
        }
        SetArchived::NAME => {
            let run = |p: SetArchived| to.set_archived(p.session, p.archived);
            client.reply(id, call(params, run).await).await;
        }
        DeleteSession::NAME => {
            let result = call(params, |p: DeleteSession| to.delete_session(p.session)).await;
            client.reply(id, result).await;
        }
        ListRules::NAME => {
            let result = call(params, |p: ListRules| to.list_rules(p.dir)).await;
            client.reply(id, result).await;
        }
        RemoveRule::NAME => {
            let result = call(params, |p: RemoveRule| to.remove_rule(p.rule)).await;
            client.reply(id, result).await;
        }
        ListRoles::NAME => {
            let result = call(params, |ListRoles {}| to.list_roles()).await;
            client.reply(id, result).await;
        }
        SaveRole::NAME => {
            let run = |p: SaveRole| to.save_role(p.role);
            client.reply(id, call(params, run).await).await;
        }
        DeleteRole::NAME => {
            let run = |p: DeleteRole| to.delete_role(p.id);
            client.reply(id, call(params, run).await).await;
        }
        ListProviders::NAME => {
            let result = call(params, |ListProviders {}| to.list_providers()).await;
            client.reply(id, result).await;
        }
        SetApiKey::NAME if !may_set_key => {
            let error = AgentError::Refused(
                "the server takes a key only through a tunnel to its own address: use SSH, or \
                 set `allow_remote_credential_import` when the network is encrypted"
                    .to_string(),
            );
            client.fail(id, WireError::from_error(&error)).await;
        }
        SetApiKey::NAME => {
            let run = |p: SetApiKey| to.set_api_key(p.provider, p.key);
            client.reply(id, call(params, run).await).await;
        }
        Cancel::NAME => {
            let result = call(params, |p: Cancel| to.cancel(p.turn)).await;
            client.reply(id, result).await;
        }
        Respond::NAME => {
            let run = |p: Respond| to.respond(p.session, p.approval, p.answer);
            client.reply(id, call(params, run).await).await;
        }
        ForkSession::NAME => {
            let run = |p: ForkSession| to.fork_session(p.session, p.at, p.key);
            client.reply(id, call(params, run).await).await;
        }
        Search::NAME => {
            let run = |p: Search| to.search(p.text, p.after, p.limit);
            client.reply(id, call(params, run).await).await;
        }
        Compact::NAME => {
            let result = call(params, |p: Compact| to.compact(p.session)).await;
            client.reply(id, result).await;
        }
        AnswerQuestion::NAME => {
            let run = |p: AnswerQuestion| to.answer(p.session, p.question, p.reply);
            client.reply(id, call(params, run).await).await;
        }
        WatchSessions::NAME => match to.watch_sessions().await {
            Ok(sessions) => client.follow(id, sessions).await,
            Err(error) => client.fail(id, WireError::from_error(&error)).await,
        },
        Subscribe::NAME => {
            let Subscribe { session, after } = match read(params) {
                Ok(params) => params,
                Err(error) => return client.fail(id, error).await,
            };
            match to.subscribe(session, after).await {
                Ok(events) => client.follow(id, events).await,
                Err(error) => client.fail(id, WireError::from_error(&error)).await,
            }
        }
        _ => client.fail(id, unknown(method)).await,
    }
}

async fn auth_method(
    to: &dyn AuthService,
    client: &Client,
    id: u64,
    method: &str,
    params: Value,
    may_import: bool,
) {
    use auth::{GetHostId, Import, Logout, Status};
    match method {
        GetHostId::NAME => {
            let result = call(params, |GetHostId {}| to.host_id()).await;
            client.reply(id, result).await;
        }
        Import::NAME if !may_import => {
            let error = AuthError::Refused(
                "the server takes credentials only through a tunnel to its own address: use \
                 SSH, or set `allow_remote_credential_import` when the network is encrypted"
                    .to_string(),
            );
            client.fail(id, WireError::from_error(&error)).await;
        }
        Import::NAME => {
            let result = call(params, |p: Import| to.import(p.record)).await;
            client.reply(id, result).await;
        }
        Status::NAME => {
            let result = call(params, |p: Status| to.status(p.provider)).await;
            client.reply(id, result).await;
        }
        Logout::NAME => {
            let result = call(params, |p: Logout| to.logout(p.provider)).await;
            client.reply(id, result).await;
        }
        _ => client.fail(id, unknown(method)).await,
    }
}

async fn ui_method(to: &dyn UiFeed, client: &Client, id: u64, method: &str, params: Value) {
    match method {
        ui::Subscribe::NAME => match to.subscribe().await {
            Ok(events) => client.follow(id, events).await,
            Err(error) => client.fail(id, WireError::from_error(&error)).await,
        },
        ui::Invoke::NAME => {
            let run = |p: ui::Invoke| to.invoke(p.id, p.action);
            client.reply(id, call(params, run).await).await;
        }
        _ => client.fail(id, unknown(method)).await,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use contract_agent::{
        AgentId, AgentInfo, Answer, ApprovalId, Effort, EventStream, Listing, Mode, ModelId,
        ModelInfo, Prompted, ProviderId, ProviderInfo, QuestionId, QueuedId, Reply, RequestKey,
        Result, RoleInfo, Roles, RuleId, SearchCursor, SearchPage, Secret, Seq, SessionCursor,
        SessionId, SessionListStream, SessionOpts, SessionPage, StoredRule, TurnId, UserInput,
        WhenBusy,
    };
    use mh_core::async_trait;

    use super::*;

    /// Takes keys, and does nothing else.
    #[derive(Default)]
    struct Keys(Mutex<Vec<(String, Option<String>)>>);

    #[async_trait]
    impl AgentService for Keys {
        async fn set_api_key(&self, provider: ProviderId, key: Option<Secret>) -> Result<()> {
            let key = key.map(|key| key.expose().to_string());
            self.0.lock().unwrap().push((provider.to_string(), key));
            Ok(())
        }

        async fn list_agents(&self) -> Result<Vec<AgentInfo>> {
            unimplemented!()
        }
        async fn list_models(&self) -> Result<Vec<ModelInfo>> {
            unimplemented!()
        }
        async fn create_session(&self, _: SessionOpts, _: RequestKey) -> Result<SessionId> {
            unimplemented!()
        }
        async fn list_directories(&self, _: Option<PathBuf>) -> Result<Listing> {
            unimplemented!()
        }
        async fn list_sessions(&self, _: Option<SessionCursor>, _: u32) -> Result<SessionPage> {
            unimplemented!()
        }
        async fn watch_sessions(&self) -> Result<SessionListStream> {
            unimplemented!()
        }
        async fn set_model(
            &self,
            _: SessionId,
            _: Option<ModelId>,
            _: Option<Effort>,
        ) -> Result<()> {
            unimplemented!()
        }
        async fn set_mode(&self, _: SessionId, _: Mode) -> Result<()> {
            unimplemented!()
        }
        async fn prompt(
            &self,
            _: SessionId,
            _: UserInput,
            _: RequestKey,
            _: WhenBusy,
        ) -> Result<Prompted> {
            unimplemented!()
        }
        async fn unqueue(&self, _: SessionId, _: QueuedId) -> Result<()> {
            unimplemented!()
        }
        async fn cancel(&self, _: TurnId) -> Result<()> {
            unimplemented!()
        }
        async fn rename_session(&self, _: SessionId, _: Option<String>) -> Result<()> {
            unimplemented!()
        }
        async fn set_archived(&self, _: SessionId, _: bool) -> Result<()> {
            unimplemented!()
        }
        async fn delete_session(&self, _: SessionId) -> Result<()> {
            unimplemented!()
        }
        async fn list_rules(&self, _: Option<PathBuf>) -> Result<Vec<StoredRule>> {
            unimplemented!()
        }
        async fn remove_rule(&self, _: RuleId) -> Result<()> {
            unimplemented!()
        }
        async fn list_roles(&self) -> Result<Roles> {
            unimplemented!()
        }
        async fn save_role(&self, _: RoleInfo) -> Result<()> {
            unimplemented!()
        }
        async fn delete_role(&self, _: AgentId) -> Result<()> {
            unimplemented!()
        }
        async fn list_providers(&self) -> Result<Vec<ProviderInfo>> {
            unimplemented!()
        }
        async fn respond(&self, _: SessionId, _: ApprovalId, _: Answer) -> Result<()> {
            unimplemented!()
        }
        async fn answer(&self, _: SessionId, _: QuestionId, _: Reply) -> Result<()> {
            unimplemented!()
        }
        async fn compact(&self, _: SessionId) -> Result<()> {
            unimplemented!()
        }
        async fn fork_session(&self, _: SessionId, _: Seq, _: RequestKey) -> Result<SessionId> {
            unimplemented!()
        }
        async fn search(&self, _: String, _: Option<SearchCursor>, _: u32) -> Result<SearchPage> {
            unimplemented!()
        }
        async fn subscribe(&self, _: SessionId, _: Option<Seq>) -> Result<EventStream> {
            unimplemented!()
        }
    }

    /// A key is a secret, and the connection is not encrypted. So it comes only from
    /// this machine, where an SSH tunnel ends too.
    #[tokio::test]
    async fn a_key_comes_only_from_this_machine() {
        let keys = Arc::new(Keys::default());
        let server = |allow_remote_import| Server {
            agent: Some(keys.clone()),
            auth: None,
            ui: None,
            workspace: None,
            terminal: None,
            jobs: None,
            token: [0; 32],
            allow_remote_import,
        };
        let set = async |server: &Server, peer: &str| {
            let (client, mut sent) = Client::at(peer.parse().unwrap());
            let request = Request {
                id: 7,
                method: "agent.service.set_api_key".to_string(),
                params: json!({"provider": "p", "key": "sk-secret"}),
            };
            server.dispatch(&client, request).await;
            let answer: Value = serde_json::from_str(&sent.recv().await.unwrap()).unwrap();
            // The key is in no answer.
            assert!(!answer.to_string().contains("sk-secret"), "{answer}");
            answer
        };
        let strict = server(false);
        for near in ["127.0.0.1:5000", "[::1]:5000", "[::ffff:127.0.0.1]:5000"] {
            let answer = set(&strict, near).await;
            assert_eq!(answer, json!({"id": 7, "result": null}), "{near}");
        }
        assert_eq!(keys.0.lock().unwrap().len(), 3);
        for far in ["100.64.0.1:5000", "192.168.1.9:5000", "[fd7a::1]:5000"] {
            let answer = set(&strict, far).await;
            assert_eq!(answer["error"]["code"], "refused", "{far}: {answer}");
            let why = answer["error"]["message"].as_str().unwrap_or_default();
            assert!(why.contains("only through a tunnel"), "{far}: {answer}");
        }
        assert_eq!(keys.0.lock().unwrap().len(), 3, "no key from far was taken");
        // The owner of the server can say that the network is safe.
        let open = server(true);
        let answer = set(&open, "100.64.0.1:5000").await;
        assert_eq!(answer, json!({"id": 7, "result": null}));
        let last = keys.0.lock().unwrap().pop().unwrap();
        assert_eq!(last, ("p".to_string(), Some("sk-secret".to_string())));
    }

    #[test]
    fn which_addresses_are_local() {
        for (ip, expected) in [
            ("127.0.0.1", true),
            ("::1", true),
            ("::ffff:127.0.0.1", true),
            ("100.64.0.1", false),
            ("fd7a::1", false),
        ] {
            assert_eq!(is_local(ip.parse().unwrap()), expected, "{ip}");
        }
    }
}
