# Agent 與 Session

Session 的唯一真相是一份 append-only 的事件 log。Agent loop、UI 和遠端 client 的狀態都從這份 log 推導出來。

## AgentService

UI 和遠端 client 的對話、session、核准都只靠這個 contract。登入走 `AuthService`，agent 端插件的 UI 貢獻走 `UiFeed`。

```rust
#[async_trait]
pub trait AgentService: Send + Sync {
    async fn list_agents(&self) -> Result<Vec<AgentInfo>>;

    async fn create_session(&self, opts: SessionOpts) -> Result<SessionId>;
    async fn list_sessions(&self) -> Result<Vec<SessionInfo>>;

    /// `key` 讓重送的請求不會開出第二個 turn。
    async fn prompt(&self, session: SessionId, input: UserInput, key: RequestKey)
        -> Result<TurnId>;
    async fn cancel(&self, turn: TurnId) -> Result<()>;

    /// 回答一個等待中的核准請求。
    async fn respond(&self, session: SessionId, request: RequestId, answer: Answer)
        -> Result<()>;

    /// 從 `after` 之後開始訂閱；`None` 表示從頭。
    async fn subscribe(&self, session: SessionId, after: Option<Seq>)
        -> Result<EventStream>;
}

pub struct SessionOpts {
    pub agent: AgentId,            // 用哪個 agent 定義
    pub parent: Option<SessionId>, // 由哪個 session 開出來；None 表示使用者開的
    pub cwd: Option<PathBuf>,      // None 表示用 server 的預設工作目錄
}

pub struct SessionInfo {
    pub id: SessionId,
    pub agent: AgentId,
    pub parent: Option<SessionId>,
    pub cwd: PathBuf,
    pub title: String,
    pub state: SessionState, // Idle | Running | WaitingApproval
    pub last_seq: Seq,
    pub updated_at: Timestamp,
}

pub struct AgentInfo {
    pub id: AgentId,
    pub description: String,
    pub model: Option<ModelId>,
}

pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost: Option<Cost>, // provider 表裡有價格才算得出來
}
```

## 呼叫語意

| 情況 | 行為 |
| --- | --- |
| `prompt` 時 session 正在跑 turn | 回傳 `SessionBusy`。第一版不排隊，也不打斷進行中的 turn |
| `prompt` 重送同一個 `RequestKey` | 回傳原本的 `TurnId`。Key 存在 `TurnStarted` 事件裡，範圍是單一 session，跟著 log 一起保留 |
| `prompt` 用同一個 key 但輸入不同 | 回傳 `KeyConflict` |
| `respond` 時請求已經有答案 | 答案相同就回傳成功；不同就回傳 `AlreadyResolved` 和原本的答案 |
| `cancel` 時 turn 已經結束 | 回傳成功。`TurnId` 全域唯一，所以不需要 `SessionId` |
| `list_sessions` | 回傳全部，不分頁。第一版是單人使用 |
| `subscribe` 的 `after` 大於目前最大的 `seq` | 回傳 `CursorAhead`。Client 丟掉本地狀態，從頭訂閱 |

## 多 agent

第一版的 contract 就帶著多 agent 需要的欄位和事件，之後加功能不用改協定。

- 一個 session 屬於一個 agent 定義。Agent 定義決定 system prompt、模型和可用的 tool。
- 多個 session 可以同時有進行中的 turn。同一個 session 一次只有一個 turn。
- Agent 呼叫另一個 agent，就是開一個 `parent` 指向自己的子 session，對它 `prompt`，再等它的 `TurnEnded`。
- 子 session 有自己的事件 log。父 session 的 log 只記 `ChildSessionStarted` 和 `ChildSessionEnded`。
- UI 用這兩個事件和 `SessionInfo` 裡的 `parent` 畫出 agent 樹，並分別訂閱每個 session。
- 取消父 session 的 turn 會一併取消它開出來的子 session。

第一版實作到這裡：contract 有這些欄位和事件，`agent-default` 支援多個 session 同時跑。把「呼叫另一個 agent」包成 tool 的插件，以及 agent 樹的畫面，不在第一版。

## Agent 定義

Agent 定義由插件註冊，不寫在 profile 裡。

```rust
pub trait AgentRegistry: Send + Sync {
    fn register(&self, def: AgentDef) -> Result<AgentHandle>;
    fn unregister(&self, handle: AgentHandle);
    fn list(&self) -> Vec<AgentInfo>;
}

pub struct AgentDef {
    pub id: AgentId,
    pub description: String,
    pub system_prompt: String,
    pub model: Option<ModelId>, // None 表示用預設模型
    pub tools: ToolFilter,      // 這個 agent 能用哪些 tool
}
```

- `agent-default` 提供 `AgentRegistry`，並自己註冊 `default` 這個定義。
- 其他插件在 `apply` 裡註冊自己的定義，並用 `ctx.effect` 登記 `unregister`。
- 插件卸載時，用它的 agent 定義的 session 會被取消目前的 turn。它掛在 `context.build` 和 `tool.before` 上的 handler 也會跟著消失，讓 turn 在少了這些 handler 的情況下跑完並不安全。
- `AgentDef` 是純資料，所以 Rust 和 TS 插件都能註冊。
- `ToolFilter` 是一份 tool 名稱的允許清單，或「全部」。
- 需要改變 loop 行為的 agent，由同一個插件監聽 `context.build` 和 `tool.before`，再依 session 的 agent id 決定要不要介入。
- `AgentService::list_agents` 回傳的就是這份清單。

## Session 事件

事件分成兩類。Durable 事件寫進 log，每個 session 內有遞增的 `seq`。Live 事件只送給當下的訂閱者，不重播。

| 事件 | 類別 | 內容 |
| --- | --- | --- |
| `SessionCreated` | Durable | Agent 定義、父 session、工作目錄 |
| `UserMessage` | Durable | 使用者輸入，或父 agent 送來的輸入 |
| `TurnStarted` | Durable | Turn id 和這次 `prompt` 的 `RequestKey` |
| `AssistantDelta` | Live | 串流中的文字片段，帶 turn id 和位移 |
| `AssistantMessage` | Durable | 完整的一則回覆，含 tool call 和這次模型呼叫的 `Usage` |
| `ApprovalRequested` | Durable | 哪個 tool call 在等核准 |
| `ApprovalResolved` | Durable | 核准或拒絕 |
| `ToolProgress` | Live | Tool 執行中的輸出 |
| `ToolResult` | Durable | Tool 的結果或錯誤 |
| `ChildSessionStarted` | Durable | 子 session 的 id 和它的 agent 定義 |
| `ChildSessionEnded` | Durable | 子 session 的 id 和結果 |
| `TurnEnded` | Durable | 完成、取消或失敗，原因，以及整個 turn 加總的 `Usage` |
| `Compacted` | Durable | 預留。第一版不壓縮歷史，也不會產生這個事件 |

`seq` 從 1 開始。`after: None` 表示從頭，`after: Some(n)` 表示從 n+1 開始。

訂閱者重連時先收到游標之後的 durable 事件，再收到一份快照：進行中那則回覆到目前為止的全文，以及它的位移。之後收到的 `AssistantDelta`，位移小於快照位移的就丟掉。進行中的 `ToolProgress` 不補送。

## 預設的 agent loop

`agent-default` 需要 `Llm`、`ToolRegistry`、`SessionStore`，提供 `AgentService`。一個 turn 的步驟：

1. 寫入 `UserMessage` 和 `TurnStarted`。
2. 發出攔截事件 `context.build`，得到要送給模型的訊息。
3. 呼叫 `Llm` 串流；邊收邊發 `AssistantDelta`，結束時寫入 `AssistantMessage`。
4. 對每個 tool call 發出攔截事件 `tool.before`。Handler 可以放行、改寫、拒絕，或要求核准。
5. 執行 tool，發出 `tool.after`，寫入 `ToolResult`。
6. 還有 tool call 就回到步驟 2；沒有就寫入 `TurnEnded`。

其他規則：

- 每個 turn 有自己的 cancellation token，tool 的 task 都掛在它底下。`cancel` 之後一定會寫入 `TurnEnded`。卸載 `agent-default` 時，turn 的 task 在[寬限時間](runtime-core.md#task-的取消)內寫入 `TurnEnded`；來不及寫的，由下次啟動時補上。
- 一則回覆裡有多個 tool call 時，第一版依序執行，不並發。
- Tool 的輸出有大小上限，建議 64 KB。超過的部分截斷，完整輸出存成資料目錄下的檔案，`ToolResult` 裡留下路徑。
- `tool-fs` 只能碰 session 的 `cwd` 底下的路徑。`tool-shell` 不受這個限制，所以它永遠要核准。
- Process 在 turn 中途死掉時，下次啟動會補三種事件：沒有結尾的 turn 補上失敗的 `TurnEnded`，沒有結果的 tool call 補上錯誤的 `ToolResult`，沒有答案的核准請求補上拒絕的 `ApprovalResolved`。這樣 log 永遠能重建出合法的 context。
- 核准政策是一個監聽 `tool.before` 的插件，不寫在 agent loop 裡。

## Agent 這一層的其他 contract

| Contract | 職責 | 第一版的實作 |
| --- | --- | --- |
| `Llm` | 把訊息和 tool 定義送給模型，回傳串流 | llm-core 加三個協定插件 |
| `ToolRegistry` | 註冊、列出、執行 tool | `tools-core`，另有檔案和 shell 兩個 tool 插件 |
| `SessionStore` | 寫入和讀取事件 log | `session-sqlite` |
| AgentRegistry | 註冊和列出 agent 定義 | 由 agent-default 提供 |

## Tool 核准

預設只有有副作用的 tool 會問使用者。

```rust
pub struct ToolBefore {
    pub session: SessionId,
    pub call: ToolCall,
    pub side_effect: bool,
    pub approval: Approval, // Undecided | Approved { by: PluginName }
}
```

- 每個 tool 在註冊時宣告自己有沒有副作用。沒宣告的一律當成有。
- Shell tool 永遠算有副作用，因為核心無法判斷一條命令會做什麼。
- `approval-default` 用預設的優先權 0 監聽 `tool.before`。事件有副作用而且 `approval` 還是 `Undecided` 時，它呼叫 `agent-default` 提供的 `Approvals::request` 並等結果。
- `Approvals::request` 寫入 `ApprovalRequested`，等使用者透過 `respond` 回答，再寫入 `ApprovalResolved`。使用者核准就把 `approval` 設成 `Approved` 並回傳 `Continue`；拒絕就回傳 `Reject`。
- Auto mode 不內建。使用者寫一個插件，用比 `approval-default` 更前面的優先權監聽 `tool.before`，對自己放行的呼叫把 `approval` 設成 `Approved`，然後回傳 `Continue`。
- 其他 handler 照常執行。`approval-default` 看到已經核准的呼叫就不再詢問。
- 整條 handler 跑完後，有副作用的呼叫如果還是 `Undecided`，agent loop 拒絕執行。沒有載入任何核准插件時，結果是全部拒絕，不是全部放行。
- Auto mode 插件可以用 Rust 或 TypeScript 寫，跟 `approval-default` 並存。
