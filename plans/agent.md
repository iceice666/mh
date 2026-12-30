# Agent 與 Session

Session 的唯一真相是一份 append-only 的事件 log。Agent loop、UI 和遠端 client 的狀態都從這份 log 推導出來。

## AgentService

UI 和遠端 client 的對話、session、核准都只靠這個 contract。登入走 `AuthService`，agent 端插件的 UI 貢獻走 `UiFeed`。

```rust
#[async_trait]
pub trait AgentService: Send + Sync {
    async fn list_agents(&self) -> Result<Vec<AgentInfo>>;
    async fn list_models(&self) -> Result<Vec<ModelInfo>>;

    /// 列出一個目錄底下的目錄，讓使用者挑工作目錄。`None` 是預設的工作目錄。
    async fn list_directories(&self, path: Option<PathBuf>) -> Result<Listing>;

    /// `key` 讓重送的請求不會開出第二個 session。
    async fn create_session(&self, opts: SessionOpts, key: RequestKey) -> Result<SessionId>;
    /// 依 `updated_at` 由新到舊，一次一頁。
    async fn list_sessions(&self, after: Option<SessionCursor>, limit: u32)
        -> Result<SessionPage>;
    /// 先送目前所有的 session，再送之後的變更。
    async fn watch_sessions(&self) -> Result<SessionListStream>;
    /// `None` 表示改回 agent 定義的模型。
    async fn set_model(&self, session: SessionId, model: Option<ModelId>) -> Result<()>;

    /// `key` 讓重送的請求不會開出第二個 turn。
    async fn prompt(&self, session: SessionId, input: UserInput, key: RequestKey)
        -> Result<TurnId>;
    async fn cancel(&self, turn: TurnId) -> Result<()>;

    /// 回答一個等待中的核准請求。
    async fn respond(&self, session: SessionId, approval: ApprovalId, answer: Answer)
        -> Result<()>;

    /// 從 `after` 之後開始訂閱；`None` 表示從頭。
    async fn subscribe(&self, session: SessionId, after: Option<Seq>)
        -> Result<EventStream>;
}

pub struct SessionOpts {
    pub agent: AgentId,             // 用哪個 agent 定義
    pub model: Option<ModelId>,     // None 表示用 agent 定義的模型
    pub parent: Option<ParentTurn>, // 由哪個 turn 開出來；None 表示使用者開的
    pub cwd: Option<PathBuf>,       // None 表示用 server 的預設工作目錄
}

pub struct Listing {
    pub path: PathBuf, // 絕對路徑，symlink 已經解析過
    pub parent: Option<PathBuf>,
    pub names: Vec<String>, // 照名稱排，包括隱藏的
    pub is_cut: bool,       // 超過 2000 個，後面的沒有列出來
}

pub struct ParentTurn {
    pub session: SessionId,
    pub turn: TurnId,
}

pub struct SessionInfo {
    pub id: SessionId,
    pub agent: AgentId,
    pub model: Option<ModelId>, // 下一個 turn 會用的模型；None 表示哪裡都沒有指定
    pub parent: Option<ParentTurn>,
    pub cwd: PathBuf,
    pub title: String,  // 第一則 UserMessage 的開頭
    pub state: SessionState, // Idle | Running | WaitingApproval
    pub last_seq: Seq,
    pub updated_at: Timestamp,
}

pub struct SessionPage {
    pub sessions: Vec<SessionInfo>,
    pub next: Option<SessionCursor>, // None 表示沒有下一頁
}

pub struct AgentInfo {
    pub id: AgentId,
    pub description: String,
    pub model: Option<ModelId>,
}

pub struct ModelInfo {
    pub id: ModelId, // `provider/model`
    pub context_window: Option<u64>,
}

pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost: Option<Cost>, // provider 表裡有價格才算得出來
}
```

兩個訂閱送出的東西：

```rust
/// `EventStream` 的元素。
pub enum SessionItem {
    Durable { seq: Seq, event: SessionEvent },
    Live(LiveEvent),
    /// 到目前為止的 durable 事件都送完了。帶著進行中那則回覆的內容，沒有就是 None。
    /// 每次訂閱開始、重連之後，以及漏掉 live 事件之後各送一次。
    Snapshot(Option<ReplySnapshot>),
    /// 游標對不上。Client 丟掉這個 session 的本地狀態，接著會從頭收到全部事件。
    Reset,
}

/// `SessionListStream` 的元素。
pub enum SessionListItem {
    Session(SessionInfo), // 快照裡的一筆，或之後新增、變更的一筆
    SnapshotEnd,          // 快照送完了；client 丟掉這份快照裡沒有的 session
}
```

- 模型的優先順序：session 的 `model`、agent 定義的 `model`、`llm-core` 的 `default_model`。
- `title` 取第一則 `UserMessage` 的前 60 個字（建議值），所以也是從 log 推導出來的。
- 第一版沒有刪除和改名 session 的入口。
- 哪裡都沒有指定模型時，`prompt` 回傳 `NoModel`，不寫任何事件。
- `cwd` 要是存在的目錄的絕對路徑，不是就回傳 `InvalidCwd`。開頭可以是 `~`，由 agent 這一端換成自己的家目錄，因為遠端的 client 不知道它在哪裡。沒有指定 `cwd`、agent 也沒有預設值時回傳 `NoDirectory`；[daemon](profiles.md#daemon) 就沒有預設值。`SessionCreated` 另外記下這次請求有沒有指定 `cwd`，重送時才比對得出來。
- `list_directories` 可以列出 agent 那台機器上使用者讀得到的任何目錄，不限於某個 `cwd`。這沒有多給 client 權限，因為它本來就能用任何目錄開 session。它只給名稱，不給檔案，模型也呼叫不到它。
- 開子 session 時先在父 session 寫 `ChildSessionStarted`，再寫 `SessionCreated`。中間斷掉的話，父 turn 結束時把它記成 `Unused`。
- 請求一旦開始就會做完，呼叫者中途放棄也一樣。

## 呼叫語意

| 情況 | 行為 |
| --- | --- |
| `create_session` 重送同一個 `RequestKey` | 回傳原本的 `SessionId`。Key 存在 `SessionCreated` 事件裡，範圍是整個 server |
| `create_session` 用同一個 key 但選項不同 | 回傳 `KeyConflict` |
| `prompt` 重送同一個 `RequestKey` | 回傳原本的 `TurnId`，那個 turn 還在跑也一樣。Key 存在 `TurnStarted` 事件裡，範圍是單一 session，跟著 log 一起保留 |
| `prompt` 用同一個 key 但輸入不同 | 回傳 `KeyConflict` |
| `prompt` 用新的 key，但 session 正在跑 turn | 回傳 `SessionBusy`。第一版不排隊，也不打斷進行中的 turn |
| `prompt` 時 session 的 agent 定義不在 | 回傳 `AgentUnavailable`，不寫任何事件。這個 session 仍然可以列出和訂閱 |
| `prompt` 的對象是父 turn 已經結束的子 session | 回傳 `SessionClosed` |
| `prompt` 的輸入超過上限，建議 4 MB | 回傳 `TooLarge`，不寫任何事件。本機呼叫也一樣，理由見[訊息格式](remote.md#訊息格式) |
| `set_model` 時 session 正在跑 turn | 回傳 `SessionBusy` |
| `respond` 時請求已經有答案 | 答案相同就回傳成功；不同就回傳 `AlreadyResolved` 和原本的答案 |
| `cancel` 時 turn 已經結束 | 回傳成功。`TurnId` 全域唯一，所以不需要 `SessionId` |
| `list_sessions` | 一頁最多 200 筆（建議值），用回傳的游標取下一頁 |
| `subscribe` 的 `after` 大於目前最大的 `seq` | 回傳 `CursorAhead`。Client 丟掉本地狀態，從頭訂閱 |

## 多 agent

第一版的 contract 就帶著多 agent 需要的欄位和事件，之後加「呼叫另一個 agent」的 tool 不用改協定。

- 一個 session 屬於一個 agent 定義。Agent 定義決定 system prompt、模型和可用的 tool。
- 多個 session 可以同時有進行中的 turn。同一個 session 一次只有一個 turn。
- Agent 呼叫另一個 agent，就是開一個 `parent` 指向自己目前這個 turn 的子 session，對它 `prompt`，再等它的 `TurnEnded`。
- 子 session 屬於開出它的那個 turn。那個 turn 結束後，子 session 不能再 `prompt`。
- 子 session 有自己的事件 log。父 session 的 log 只記 `ChildSessionStarted` 和 `ChildSessionEnded`。
- UI 用這兩個事件和 `SessionInfo` 裡的 `parent` 畫出 agent 樹，並分別訂閱每個 session。
- 在已經結束的 turn 底下開子 session，回傳 `SessionClosed`。
- 取消一個 turn 會一併取消它開出來的子 session，也就是 `parent.turn` 是這個 turn 的所有 session。

第一版實作到這裡：contract 有這些欄位和事件，`agent-default` 支援多個 session 同時跑。把「呼叫另一個 agent」包成 tool 的插件，以及 agent 樹的畫面，不在第一版。父 turn 結束後還能繼續對話的子 agent 也不在這個範圍，到時候要改協定。

## Agent 定義

Agent 定義由插件註冊，不寫在 profile 裡。

```rust
pub trait AgentRegistry: Send + Sync {
    /// 註冊者的 scope 結束時自動移除。
    fn register(&self, ctx: &Context, def: AgentDef) -> Result<()>;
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
- 其他插件在 `apply` 裡註冊自己的定義。註冊照 [registry 的形狀](contracts.md#registry)，不用自己登記撤銷。
- 插件卸載時，用它的 agent 定義的 session 會被取消目前的 turn。它掛在 `context.build` 和 `tool.before` 上的 handler 也會跟著消失，讓 turn 在少了這些 handler 的情況下跑完並不安全。
- 定義不在的期間，這些 session 的 `prompt` 回傳 `AgentUnavailable`。定義回來後就能繼續對話。
- `AgentDef` 是純資料，所以 Rust 和 TS 插件都能註冊。
- `ToolFilter` 是一份 tool 名稱的允許清單，或「全部」。
- 需要改變 loop 行為的 agent，由同一個插件監聽 `context.build` 和 `tool.before`，再依事件上的 `agent` 決定要不要介入。
- `AgentService::list_agents` 回傳的就是這份清單。

## Session 事件

事件分成兩類。Durable 事件寫進 log，每個 session 內有遞增的 `seq`。Live 事件只送給當下的訂閱者，不重播。

| 事件 | 類別 | 內容 |
| --- | --- | --- |
| `SessionCreated` | Durable | Agent 定義、模型、父 turn、工作目錄，以及這次 `create_session` 的 `RequestKey` |
| `UserMessage` | Durable | 使用者輸入，或父 agent 送來的輸入 |
| `TurnStarted` | Durable | Turn id 和這次 `prompt` 的 `RequestKey` |
| `ModelChanged` | Durable | `set_model` 之後的模型 |
| `AssistantDelta` | Live | 串流中的文字片段，帶 turn id、第幾則回覆、第幾次嘗試和位移 |
| `AssistantMessage` | Durable | 一則回覆，含 tool call 和這次模型呼叫的 `Usage`；串流被中斷時標成不完整 |
| `ApprovalRequested` | Durable | 等核准的呼叫：tool 名稱和參數，以及發起它的 tool call |
| `ApprovalResolved` | Durable | 核准或拒絕 |
| `ToolProgress` | Live | Tool 執行中的輸出 |
| `ToolResult` | Durable | Tool 的結果或錯誤 |
| `ChildSessionStarted` | Durable | 子 session 的 id 和它的 agent 定義 |
| `ChildSessionEnded` | Durable | 子 session 的 id 和結果 |
| `TurnEnded` | Durable | 完成、取消或失敗，原因，以及整個 turn 加總的 `Usage` |
| `Compacted` | Durable | 預留。第一版不壓縮歷史，也不會產生這個事件 |

`seq` 從 1 開始。`after: None` 表示從頭，`after: Some(n)` 表示從 n+1 開始。

一個 turn 可能呼叫模型好幾次，每次產生一則回覆；一則回覆又可能因為重試而重來。所以 `AssistantDelta` 帶三個值：第幾則回覆、第幾次嘗試、這次嘗試裡的位移。重試時嘗試次數加一，位移從 0 重來；client 收到較新的嘗試，就丟掉這則回覆已經顯示的文字。

訂閱開始時先收到游標之後的 durable 事件，再收到一份快照：進行中那則回覆是第幾則、第幾次嘗試、到目前為止的全文和位移。之後收到的 `AssistantDelta`，跟快照是同一則、同一次嘗試，而且位移小於快照位移的就丟掉。進行中的 `ToolProgress` 不補送。

### Log 的不變式

不論 turn 怎麼結束，寫入 `TurnEnded` 之前都要成立：

- 每個 tool call 都有 `ToolResult`。
- 每個 `ApprovalRequested` 都有 `ApprovalResolved`。

這樣 log 永遠能重建出合法的 context。各種結束方式要補的事件：

| 結束方式 | 補上的事件 |
| --- | --- |
| 任何方式 | 每個子 session 的 `ChildSessionEnded`。子 session 進行中的 turn 先取消，等它寫完 `TurnEnded` |
| 取消或失敗 | 還沒執行和執行到一半的 tool call 補上錯誤的 `ToolResult`，等待中的核准補上拒絕的 `ApprovalResolved` |
| 使用者拒絕其中一個 tool call | 那個 call 寫入錯誤的 `ToolResult`，其餘的照常執行 |
| Process 中途死掉 | 下次啟動時補：沒有結果的 tool call 補上錯誤的 `ToolResult`，沒有答案的核准補上拒絕的 `ApprovalResolved`，最後補上失敗的 `TurnEnded` |

另外幾條：

- 補上的事件和 `TurnEnded` 在同一批裡寫入。寫不進去時 session 維持忙碌，每 5 秒重試一次。
- `UserMessage` 和 `TurnStarted` 在同一個交易裡寫入。`SessionStore` 的寫入介面一次收一批事件。
- `session-sqlite` 在 macOS 上打開 `PRAGMA fullfsync`，不然斷電時可能丟掉已經回報成功的批次。一次 commit 從 0.06 變成 3.9 毫秒。
- 寫入是 async 的，由 `session-sqlite` 的一條專用執行緒執行。一批事件不是全寫進去就是全沒寫。呼叫者在等的時候被取消，這一批仍然可能寫進去，所以取消之後不能假設它沒寫，見[實驗](milestones.md#sqlite-的事件-log-和檔案鎖的結果)。
- `SessionStore` 在每次 commit 之後照 commit 的順序發出通知。訂閱要先接上通知，再從資料庫讀游標之後的事件，然後丟掉通知裡 `seq` 已經讀過的；順序反過來會漏事件。通知的 buffer 滿了時，從資料庫補讀。
- 串流到一半被取消或失敗時，已經收到的文字仍然寫成一則 `AssistantMessage`，標成不完整。不完整的回覆只留文字，裡面的 tool call 和推理區塊丟掉。模型因為輸出上限或內容過濾而停在一半的回覆也一樣處理，而且 turn 以失敗結束。

## 預設的 agent loop

`agent-default` 需要 `Llm`、`ToolRegistry`、`SessionStore`，提供 `AgentService`、`AgentRegistry` 和 `Approvals`。一個 turn 的步驟：

1. 寫入 `UserMessage` 和 `TurnStarted`。
2. 發出攔截事件 `context.build`，得到要送給模型的訊息。
3. 呼叫 `Llm`；文字從一個 sink 進來，邊收邊發 `AssistantDelta`，呼叫回傳整則回覆之後寫入 `AssistantMessage`。
4. 對每個 tool call 呼叫 `ToolRegistry::call`。它會發出 `tool.before`、檢查核准、執行 tool、發出 `tool.after`，見 [Tool](#tool)。
5. 寫入 `ToolResult`。
6. 還有 tool call 就回到步驟 2；沒有就寫入 `TurnEnded`。

Loop 用到的事件：

| 事件 | 模式 | 誰發出 | 內容 |
| --- | --- | --- | --- |
| `context.build` | 攔截 | `agent-default` | Session、agent、turn，以及要送給模型的訊息 |
| `tool.before` | 攔截 | `tools-core` | 見 [Tool 核准](#tool-核准)的 `ToolBefore` |
| `tool.after` | 通知 | `tools-core` | Session、agent、turn、呼叫和結果 |

攔截事件被拒絕時，loop 依[拒絕的原因](runtime-core.md#事件)決定怎麼做：

| 事件 | 原因 | Loop 的反應 |
| --- | --- | --- |
| `tool.before` | `Handler` | 這個 call 寫入錯誤的 `ToolResult`，內容是拒絕的理由。Turn 繼續，由模型決定下一步 |
| `tool.before` | `Error`、`Timeout`、`Disposed` | 不執行這個 call。Turn 以失敗結束，照[不變式](#log-的不變式)補齊事件 |
| `context.build` | 任何原因 | Turn 以失敗結束 |

Handler 出問題不能當成使用者拒絕。例如核准插件在等使用者回答時被重新載入，模型不該收到「這個 tool 被拒絕了」。

`ToolRegistry::call` 回傳 `NotAllowed` 或 `Gone` 時，這個 call 寫入錯誤的 `ToolResult`，turn 繼續。

其他規則：

- 送給模型的歷史盡量只在尾端增加。改掉 `system`、tool 定義或更早的訊息，會讓 prompt cache 失效，也會讓 Claude 之前的推理失效，見[實驗](milestones.md#chat-completions-和-messages-的真實串流的結果)。所以：
  - `context.build` 的 handler 要加內容時加在尾端。它仍然可以改前面的訊息，代價寫進 contract 的文件。
  - 會變的東西，例如日期，不放進 system prompt。
  - Turn 之間有插件載入或卸載時，新的 tool 清單照常生效，接受之前的推理失效。
- Tool 的參數最多 64 層，超過就回錯誤的 `ToolResult`。由 `tools-core` 檢查，所以 tool 裡的呼叫也算。`session-sqlite` 拒絕超過 100 層的事件，因為 `serde_json` 寫得出來卻讀不回來。
- 每個 turn 有自己的 cancellation token，tool 的 task 都掛在它底下。`cancel` 之後一定會寫入 `TurnEnded`。卸載 `agent-default` 時，turn 的 task 在[寬限時間](runtime-core.md#task-的取消)內寫入 `TurnEnded`；來不及寫的，由下次啟動時補上。
- 一則回覆裡有多個 tool call 時，第一版依序執行，不並發。
- Tool 的輸出有大小上限，建議 64 KB。超過的部分截斷，完整輸出存成資料目錄下的檔案，`ToolResult` 裡留下輸出的 id。模型用 `tools-core` 內建的 `read_output` 讀回其餘的部分；它沒有副作用，只讀得到同一個 session 的輸出。
- `tool-fs` 只能碰 session 的 `cwd` 底下的路徑，比對前先解析 symlink。mh 自己的設定、資料、state、cache 四個目錄一律拒絕，即使它們在 `cwd` 底下，因為裡面有登入憑證和遠端連線的 token。`tool-shell` 不受這些限制，所以它永遠要核准。
- `tool-shell` 的 `shell` 用 `/bin/sh -c` 執行，stdin 是空的，stdout 和 stderr 走同一個 pipe。預設最多跑 120 秒，模型可以用 `timeout` 改，上限 3600 秒；時間到時已經有的輸出照樣回傳。
- 命令有自己的 process group。Shell 結束、時間到或 turn 取消時，整組都被殺掉，所以模型不能留下背景的程式。自己開新 session 的程式例外。
- 輸出最多留 16 MiB，之後的讀掉但不留，命令不會卡住。
- 只解析和比對不夠，[實驗](milestones.md#路徑限制的結果)找到三個洞，`tool-fs` 這樣補：
  - 比對之後用路上不准有 symlink 的方式打開解析出來的路徑，Linux 上是 `openat2`，macOS 上是 `openat` 加 `O_NOFOLLOW_ANY`。這樣檢查之後才被換成 symlink 的目錄進不去，往 `cwd` 外面和往 mh 自己的目錄都一樣。
  - 寫新檔時，路上有一個指到不存在目標的 symlink 就拒絕，不然檔案會建在 symlink 指的地方。
  - 只收一般檔案，型別從開好的檔案讀。讀 FIFO 會卡住。
- mh 自己的四個目錄在 `tool-fs` 的 `apply` 裡先建好，再解析。目錄還不存在時，macOS 上換個大小寫就能繞過比對。
- 同一個目錄可以有另一個不經過 symlink 的路徑，例如 macOS 的 `/System/Volumes/Data`。所以除了比路徑，還要比路上每個目錄的 device 和 inode。
- `cwd` 在 session 建立時解析一次。比對是一段一段比，不比字串。
- Hardlink 擋不住：`cwd` 裡一個指到外面檔案的 hardlink 讀得到也寫得到。
- Process 在 turn 中途死掉時，下次啟動照[不變式](#log-的不變式)補齊。這個補救假設資料目錄只有一個 process 在寫，由[資料目錄的鎖](profiles.md#檔案位置)保證。
- 核准政策是一個監聽 `tool.before` 的插件，不寫在 agent loop 裡。

## Agent 這一層的其他 contract

| Contract | 職責 | 第一版的實作 |
| --- | --- | --- |
| `Llm` | 把訊息和 tool 定義送給模型，文字邊收邊送進 sink，最後回傳整則回覆 | `llm-core` 加三個協定插件 |
| `ToolRegistry` | 註冊和列出 tool；執行一次完整的 tool 呼叫 | `tools-core`，另有檔案和 shell 兩個 tool 插件 |
| `SessionStore` | 寫入和讀取事件 log | `session-sqlite` |
| `AgentRegistry` | 註冊和列出 agent 定義 | 由 `agent-default` 提供 |
| `Approvals` | 寫入核准請求，等使用者回答 | 由 `agent-default` 提供 |

## Tool

```rust
#[async_trait]
pub trait ToolRegistry: Send + Sync {
    /// 註冊者的 scope 結束時自動移除。名稱重複時回傳錯誤。
    fn register(&self, ctx: &Context, tool: ToolDef) -> Result<()>;
    fn list(&self, filter: &ToolFilter) -> Vec<ToolInfo>;
    /// 一次完整的 tool 呼叫。Agent loop 和其他 tool 都從這裡進來。
    async fn call(&self, call: ToolCall, cx: ToolCx) -> Result<ToolOutput, CallError>;
}

pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value, // JSON Schema
    pub side_effect: bool,
    pub run: Callback<(ToolCall, ToolCx), ToolOutput>,
}

/// 每次呼叫都會拿到，tool 不用自己去查 session。
pub struct ToolCx {
    pub session: SessionId,
    pub agent: AgentId,
    pub turn: TurnId,
    pub cwd: PathBuf,
    pub allowed: ToolFilter,        // 這個 agent 能用的 tool
    pub cancel: CancellationToken,  // 取消 turn 時觸發
    pub progress: ProgressSink,     // ToolProgress 的出口
    pub parent: Option<ToolCallId>, // 由哪個 tool call 發起；None 表示模型直接呼叫
}

pub enum CallError {
    NotAllowed,         // 不在 agent 的允許清單裡
    Rejected(Rejected), // tool.before 被拒絕，或沒有得到核准
    Gone,               // Tool 的插件已經卸載，或 `run` panic
}
```

`ToolRegistry::call` 依序做這些事：

1. 檢查 tool 在 `cx.allowed` 裡。
2. 發出 `tool.before`。
3. 有副作用的呼叫，檢查核准，見 [Tool 核准](#tool-核准)。
4. 呼叫 tool 的 `run`。
5. 發出 `tool.after`。
6. 截斷超過上限的輸出。

- Tool 自己的失敗是 `ToolOutput` 裡的錯誤，不是 `CallError`。
- 沒有得到核准時，`CallError::Rejected` 的原因是 `Handler`，所以 turn 會繼續。
- Tool 要呼叫別的 tool，就再呼叫一次 `ToolRegistry::call`，`cx.parent` 填自己這個 call。巢狀的呼叫走同一條流程，包括允許清單、核准和取消。`ptc-quickjs` 就是這樣做的。
- 巢狀的呼叫不寫 `ToolResult` 事件，模型只看得到最外層那個 tool 的結果。它的核准請求照樣寫進 log，所以 `ApprovalRequested` 自己帶著呼叫的內容。
- 巢狀的呼叫被拒絕、而且原因不是 `Handler` 時，`tools-core` 讓最外層的呼叫也回傳同一個 `CallError`，不管外層的 `run` 回傳什麼。所以外層的 tool 接住錯誤，也不能把 handler 出的問題變成一次普通的拒絕。

## Tool 核准

預設只有有副作用的 tool 會問使用者。

```rust
pub struct ToolBefore {
    pub session: SessionId,
    pub agent: AgentId,
    pub turn: TurnId,
    pub call: ToolCall,
    pub parent: Option<ToolCallId>,
    pub side_effect: bool,
    pub approval: Approval, // Undecided | Approved { by, digest }
}

impl ToolBefore {
    /// 把目前的呼叫標成已核准。`digest` 是 tool 名稱加參數的雜湊，由這裡計算。
    pub fn approve(&mut self, by: PluginName);
}

/// `approval-default` 用的優先權。預設優先權是 0，所以其他 handler 都排在它前面。
pub const APPROVAL_PRIORITY: i32 = 1000;
```

- 每個 tool 在註冊時宣告自己有沒有副作用。JS 插件沒寫 `sideEffect` 時當成有。
- Shell tool 永遠算有副作用，因為 mh 無法判斷一條命令會做什麼。
- `approval-default` 用 `APPROVAL_PRIORITY` 監聽 `tool.before`，排在所有用預設優先權的 handler 後面。所以使用者看到的是其他 handler 改寫之後、真正會執行的呼叫。
- 事件有副作用而且還沒核准時，`approval-default` 呼叫 `agent-default` 提供的 `Approvals::request` 並等結果。
- `Approvals::request` 寫入 `ApprovalRequested`，等使用者透過 `respond` 回答，再寫入 `ApprovalResolved`。使用者核准就呼叫 `approve` 並回傳 `Continue`；拒絕就回傳 `Reject`。Turn 在有答案之前結束時，`request` 回傳錯誤，不是拒絕。
- Auto mode 不內建。使用者寫一個插件，用預設的優先權監聽 `tool.before`，對自己放行的呼叫呼叫 `approve`，然後回傳 `Continue`。
- 其他 handler 照常執行。`approval-default` 看到已經核准、而且雜湊跟目前的呼叫相符，就不再詢問；雜湊對不上就當成還沒核准。
- 整條 handler 跑完後，`tools-core` 檢查有副作用的呼叫：`approval` 必須是 `Approved`，而且雜湊跟最後的呼叫內容相符。對不上表示核准之後又有 handler 改寫了呼叫，這時拒絕執行。
- 沒有載入任何核准插件時，結果是全部拒絕，不是全部放行。
- Auto mode 插件可以用 Rust 或 TypeScript 寫，跟 `approval-default` 並存。
