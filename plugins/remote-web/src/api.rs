//! Only the mobile operations. In particular, ids from the phone never confer
//! access, and the client cannot deserialize arbitrary SessionOpts or Answer.
use std::path::{Path as FsPath, PathBuf};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use contract_agent::{
    AgentError, AgentId, Answer, ApprovalId, MAX_PAGE, Mode, ModelId, QuestionId, Reply,
    RequestKey, SessionEvent, SessionId, SessionInfo, SessionItem, SessionOpts, TurnId, UserInput,
    WhenBusy,
};
use contract_tools::CREATIVE;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Server, Web};

/// The agent of every new session: the phone does not choose one.
const DEFAULT_AGENT: &str = "default";

pub struct Error(StatusCode, Value);
pub type Result<T = Json<Value>> = std::result::Result<T, Error>;
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}
fn missing() -> Error {
    Error(StatusCode::NOT_FOUND, json!({"error":"找不到對話或目錄。"}))
}
fn bad() -> Error {
    Error(
        StatusCode::BAD_REQUEST,
        json!({"error":"請檢查輸入、Agent、模型與模式。"}),
    )
}
impl From<AgentError> for Error {
    fn from(e: AgentError) -> Self {
        use AgentError::*;
        let body = match e {
            AlreadyResolved(answer) => json!({"error":"已處理。","allow":answer.is_approve()}),
            AlreadyAnswered(reply) => json!({"error":"已回答。","reply":reply}),
            NotFound(_) | InvalidCwd(_) => return missing(),
            Internal(_) | Transport(_) | NotExported(_) => {
                return Self(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({"error":"服務暫時無法使用，請重新同步。"}),
                );
            }
            SessionBusy => json!({"error":"正在執行，請選擇插話或排隊。"}),
            NoModel => json!({"error":"尚未設定預設模型。"}),
            KeyConflict => json!({"error":"同一請求編號的內容不同。"}),
            QueueFull => json!({"error":"佇列已滿。"}),
            _ => json!({"error":"無法執行，請重新確認任務狀態與輸入。"}),
        };
        Self(StatusCode::CONFLICT, body)
    }
}

impl Server {
    /// Check the path both before and after resolving links. Only hand back
    /// canonical paths; a saved session must still name its original directory.
    fn directory(&self, path: &FsPath) -> Option<PathBuf> {
        let inside = |p: &FsPath| self.roots.iter().any(|root| p.starts_with(root));
        if !inside(path)
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return None;
        }
        let real = path.canonicalize().ok()?;
        (inside(&real) && real.is_dir() && real.to_str().is_some()).then_some(real)
    }
    pub fn visible(&self, s: &SessionInfo) -> bool {
        s.agent.as_str() != CREATIVE
            && self.directory(&s.cwd).as_ref() == Some(&s.cwd)
            && (s.project == s.cwd || self.directory(&s.project).as_ref() == Some(&s.project))
    }
    pub async fn find(&self, id: &SessionId) -> Result<SessionInfo> {
        let mut cursor = None;
        loop {
            let page = self.agent.list_sessions(cursor, MAX_PAGE).await?;
            if let Some(s) = page.sessions.into_iter().find(|s| &s.id == id) {
                return self.visible(&s).then_some(s).ok_or_else(missing);
            }
            cursor = Some(page.next.ok_or_else(missing)?);
        }
    }
    async fn list(&self) -> Result<Vec<SessionInfo>> {
        let mut sessions = Vec::new();
        let mut cursor = None;
        loop {
            let page = self.agent.list_sessions(cursor, MAX_PAGE).await?;
            sessions.extend(page.sessions.into_iter().filter(|s| self.visible(s)));
            cursor = page.next;
            if cursor.is_none() {
                return Ok(sessions);
            }
        }
    }
}

pub fn summary(s: &SessionInfo) -> Value {
    json!({"id":s.id,"agent":s.agent,"model":s.model,"cwd":s.cwd,"project":s.project,"title":s.title,
        "state":s.state,"updated_at":s.updated_at,"active_at":s.active_at,"archived":s.archived,"mode":s.mode,"outcome":s.outcome})
}

pub async fn sessions(State(web): State<Web>) -> Result {
    Ok(Json(Value::Array(
        web.list().await?.iter().map(summary).collect(),
    )))
}
pub async fn session(State(web): State<Web>, Path(id): Path<SessionId>) -> Result {
    Ok(Json(summary(&web.find(&id).await?)))
}
pub async fn models(State(web): State<Web>) -> Result {
    let ids: Vec<_> = web
        .agent
        .list_models()
        .await?
        .into_iter()
        .map(|m| m.id)
        .collect();
    Ok(Json(json!(ids)))
}

#[derive(Deserialize)]
pub struct Folder {
    path: Option<PathBuf>,
}
pub async fn projects(State(web): State<Web>, Query(folder): Query<Folder>) -> Result {
    if let Some(path) = folder.path {
        let path = web.directory(&path).ok_or_else(missing)?;
        let listing = web.agent.list_directories(Some(path.clone())).await?;
        if listing.path != path || web.directory(&path).as_ref() != Some(&path) {
            return Err(missing());
        }
        let parent = path.parent().and_then(|p| web.directory(p));
        let directories = tokio::task::spawn_blocking(move || {
            listing
                .names
                .into_iter()
                .filter_map(|child| web.directory(&listing.path.join(child)))
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|_| missing())?;
        return Ok(Json(
            json!({"path":path,"parent":parent,"directories":directories,"is_cut":listing.is_cut}),
        ));
    }
    let mut recent = Vec::new();
    for s in web.list().await? {
        if !recent.contains(&s.cwd) {
            recent.push(s.cwd);
        }
        if recent.len() == 12 {
            break;
        }
    }
    let roots: Vec<_> = web
        .roots
        .iter()
        .filter(|r| web.directory(r).as_ref() == Some(r))
        .collect();
    Ok(Json(json!({"roots":roots,"recent":recent})))
}

fn key(value: &str) -> Result<RequestKey> {
    let uuid = uuid::Uuid::parse_str(value).map_err(|_| bad())?;
    Ok(RequestKey::new(format!("mobile:{uuid}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    key: String,
    cwd: PathBuf,
    /// Left out by the page: every session of the phone starts with the default agent.
    #[serde(default)]
    agent: Option<AgentId>,
    model: Option<ModelId>,
    mode: Mode,
}
pub async fn create(State(web): State<Web>, Json(body): Json<Create>) -> Result {
    let key = key(&body.key)?;
    let agent = body.agent.unwrap_or_else(|| AgentId::new(DEFAULT_AGENT));
    if !matches!(body.mode, Mode::Ask | Mode::Plan) || agent.as_str() == CREATIVE {
        return Err(bad());
    }
    if let Some(model) = &body.model
        && !web
            .agent
            .list_models()
            .await?
            .iter()
            .any(|m| &m.id == model)
    {
        return Err(bad());
    }
    let mut opts = SessionOpts::new(agent);
    // The picker shows canonical directories. Do not follow a newly substituted
    // alias to a different project, even if both are within the allowed roots.
    if web.directory(&body.cwd).as_ref() != Some(&body.cwd) {
        return Err(missing());
    }
    opts.cwd = Some(body.cwd);
    opts.model = body.model;
    opts.mode = body.mode;
    let id = web.agent.create_session(opts, key).await?;
    web.find(&id).await?;
    Ok(Json(json!({"id":id})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prompt {
    key: String,
    text: String,
    busy: WhenBusy,
}
pub async fn prompt(
    State(web): State<Web>,
    Path(id): Path<SessionId>,
    Json(body): Json<Prompt>,
) -> Result {
    let session = web.find(&id).await?;
    if session.mode == Mode::Full {
        return Err(Error(
            StatusCode::FORBIDDEN,
            json!({"error":"請先在桌面關閉完整權限。"}),
        ));
    }
    if body.text.trim().is_empty() {
        return Err(bad());
    }
    let result = web
        .agent
        .prompt(id, UserInput::new(body.text), key(&body.key)?, body.busy)
        .await?;
    Ok(Json(json!(result)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    approval: ApprovalId,
    allow: bool,
    note: Option<String>,
}
pub async fn respond(
    State(web): State<Web>,
    Path(id): Path<SessionId>,
    Json(body): Json<Approval>,
) -> Result {
    web.find(&id).await?;
    let answer = if body.allow {
        Answer::approve()
    } else {
        Answer::Reject { note: body.note }
    };
    web.agent.respond(id, body.approval, answer).await?;
    Ok(Json(json!({})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResponseToQuestion {
    question: QuestionId,
    reply: Reply,
}
pub async fn answer(
    State(web): State<Web>,
    Path(id): Path<SessionId>,
    Json(body): Json<ResponseToQuestion>,
) -> Result {
    web.find(&id).await?;
    web.agent.answer(id, body.question, body.reply).await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cancel {
    turn: TurnId,
}
pub async fn cancel(
    State(web): State<Web>,
    Path(id): Path<SessionId>,
    Json(body): Json<Cancel>,
) -> Result {
    web.find(&id).await?;
    // AgentService.cancel takes only a turn id. Prove ownership and liveness
    // from this session's log, then cancel exactly that id, not "the latest".
    let mut events = web.agent.subscribe(id, None).await?;
    let mut running = None;
    while let Some(item) = events.next().await {
        match item {
            SessionItem::Durable {
                event: SessionEvent::TurnStarted { turn, .. },
                ..
            } => running = Some(turn),
            SessionItem::Durable {
                event: SessionEvent::TurnEnded { .. },
                ..
            } => running = None,
            SessionItem::Snapshot(_) if running.as_ref() == Some(&body.turn) => {
                web.agent.cancel(body.turn).await?;
                return Ok(Json(json!({})));
            }
            SessionItem::Snapshot(_) | SessionItem::Reset => break,
            _ => {}
        }
    }
    Err(missing())
}
