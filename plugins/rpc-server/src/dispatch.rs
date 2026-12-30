use std::net::IpAddr;

use contract_agent::{AGENT_SERVICE, AgentService};
use contract_auth::{AUTH_SERVICE, AuthError, AuthService};
use contract_ui::{UI_FEED, UiFeed};
use rpc_protocol::{Method, Request, UNSUBSCRIBE, WireError, agent, auth, code, ui};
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

fn read<M: Method>(params: Value) -> Result<M, WireError> {
    // Without the text of the error: it could quote a token.
    serde_json::from_value(params).map_err(|_| {
        let message = format!("the parameters do not fit to `{}`", M::NAME);
        WireError::new(code::INVALID_PARAMS, message)
    })
}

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
        match (service, &self.agent, &self.auth, &self.ui) {
            (AGENT_SERVICE, Some(agent), ..) => {
                agent_method(&**agent, client, id, &method, params).await;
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
) {
    use agent::{
        Cancel, CreateSession, ListAgents, ListDirectories, ListModels, ListSessions, Prompt,
        Respond, SetModel, Subscribe, WatchSessions,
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
            let run = |p: SetModel| to.set_model(p.session, p.model);
            client.reply(id, call(params, run).await).await;
        }
        Prompt::NAME => {
            let run = |p: Prompt| to.prompt(p.session, p.input, p.key);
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
    use super::*;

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
