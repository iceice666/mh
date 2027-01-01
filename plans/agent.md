# Agent 與 Session

Session 的唯一真相是一份 append-only 的事件 log。Agent loop、UI 和遠端 client 的狀態都從這份 log 推導出來。

標著步驟 6、7、8 的內容是 [2026-12-30 重新設計 GUI](decisions.md#2026-12-30-重新設計-gui-之後)之後的規格，還沒實作；沒標的是第一版，已經做好。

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
    /// 依 `active_at` 由新到舊，一次一頁。步驟 6 之前是 `updated_at`。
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
- 第一版沒有刪除和改名 session 的入口，步驟 6 加上。
- 哪裡都沒有指定模型時，`prompt` 回傳 `NoModel`，不寫任何事件。
- `cwd` 要是存在的目錄的絕對路徑，不是就回傳 `InvalidCwd`。開頭可以是 `~`，由 agent 這一端換成自己的家目錄，因為遠端的 client 不知道它在哪裡。沒有指定 `cwd`、agent 也沒有預設值時回傳 `NoDirectory`；[daemon](profiles.md#daemon) 就沒有預設值。`SessionCreated` 另外記下這次請求有沒有指定 `cwd`，重送時才比對得出來。
- `list_directories` 可以列出 agent 那台機器上使用者讀得到的任何目錄，不限於某個 `cwd`。這沒有多給 client 權限，因為它本來就能用任何目錄開 session。它只給名稱，不給檔案，模型也呼叫不到它。
- 開子 session 時先在父 session 寫 `ChildSessionStarted`，再寫 `SessionCreated`。中間斷掉的話，父 turn 結束時把它記成 `Unused`。
- 請求一旦開始就會做完，呼叫者中途放棄也一樣。

### 步驟 6 到 8 加的呼叫

```rust
// 步驟 6
/// 多了 `busy`，說 session 正在跑 turn 時怎麼辦。回傳值也變了。見「排隊和插話」。
async fn prompt(&self, session: SessionId, input: UserInput, key: RequestKey, busy: WhenBusy)
    -> Result<Prompted>;
/// 拿掉一則還排著的輸入。
async fn unqueue(&self, session: SessionId, queued: QueuedId) -> Result<()>;

/// `None` 表示改回第一則訊息的開頭。
async fn rename_session(&self, session: SessionId, title: Option<String>) -> Result<()>;
async fn set_archived(&self, session: SessionId, archived: bool) -> Result<()>;
/// 連同子 session 和截斷的 tool 輸出一起刪掉，不能復原。
async fn delete_session(&self, session: SessionId) -> Result<()>;

/// 多了推理強度，跟模型一起改。
async fn set_model(&self, session: SessionId, model: Option<ModelId>, effort: Option<Effort>)
    -> Result<()>;
/// 見「模式和記住的規則」。
async fn set_mode(&self, session: SessionId, mode: Mode) -> Result<()>;
/// `dir` 是 `None` 時列出每個目錄的。
async fn list_rules(&self, dir: Option<PathBuf>) -> Result<Vec<StoredRule>>;
async fn remove_rule(&self, rule: RuleId) -> Result<()>;

/// 見「Provider 和 API key」。
async fn list_providers(&self) -> Result<Vec<ProviderInfo>>;
async fn set_api_key(&self, provider: ProviderId, key: Option<Secret>) -> Result<()>;

// 步驟 8
/// 回答一個等待中的問題。
async fn answer(&self, session: SessionId, question: QuestionId, reply: Reply) -> Result<()>;
async fn compact(&self, session: SessionId) -> Result<()>;
/// `at` 是一筆 `TurnEnded` 的 `seq`。
async fn fork_session(&self, session: SessionId, at: Seq, key: RequestKey)
    -> Result<SessionId>;
/// `limit` 最多是 `MAX_HITS`。
async fn search(&self, text: String, after: Option<SearchCursor>, limit: u32)
    -> Result<SearchPage>;

/// 見「自訂 role」。`list_roles` 回傳設定目錄的 role、讀不進來的檔案和 tool 清單；
/// `save_role` 寫回 `agents/<id>.md`，`delete_role` 刪掉它。
async fn list_roles(&self) -> Result<Roles>;
async fn save_role(&self, role: RoleInfo) -> Result<()>;
async fn delete_role(&self, id: AgentId) -> Result<()>;
```

型別多出來的欄位：

```rust
pub struct SessionOpts {
    // 原本的四個欄位，再加上：
    pub effort: Option<Effort>,   // 步驟 6
    pub mode: Mode,               // 步驟 6；預設是 Ask
    pub project: Option<PathBuf>, // 步驟 7：清單分組用的目錄；None 表示就是 cwd
}

pub struct SessionInfo {
    // 原本的欄位，再加上：
    pub archived: bool,           // 步驟 6
    pub effort: Option<Effort>,   // 步驟 6
    pub mode: Mode,               // 步驟 6
    pub outcome: Option<Outcome>, // 步驟 6：最後一個 turn 怎麼結束的
    pub active_at: Timestamp,     // 步驟 6：最後一個 turn 的事件的時間；清單照它排
    pub project: PathBuf,         // 步驟 7
    pub forked_from: Option<(SessionId, Seq)>, // 步驟 8
}

pub struct ModelInfo {
    // 原本的欄位，再加上：
    pub efforts: Vec<Effort>, // 步驟 6：可以選的推理強度；空的表示不能調
    pub images: Option<Vec<String>>,  // None 未知，空清單不收圖片
}

pub struct UserInput {
    pub text: String,
    pub images: Vec<Image>, // 步驟 8
}

/// 步驟 6。等級是模型清單給的字串，例如 `low`、`high`、`max`。每個模型的等級不同，所以不是 enum。
pub struct Effort(pub String);
```

- `SessionState` 在步驟 8 多一個 `WaitingAnswer`。
- `SessionItem::Durable` 多帶事件的時間 `at`，UI 用它算推理和 turn 花了多久。`SessionStore` 本來就存著。
- `SessionListItem` 多一個 `Removed(SessionId)`，給刪除用。
- `title` 是使用者改的名字；沒改過就是第一則訊息的開頭。改名最多 200 個字（建議值）。
- 封存的 session 照樣出現在 `list_sessions` 和 `watch_sessions` 裡，由 client 依 `archived` 決定要不要顯示。
- `updated_at` 跟著每一筆事件變，改名和封存也算。清單要照活動排，所以另外有 `active_at`。
- 這些修改讓遠端協定的版本變成 `2`。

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

步驟 6 加的：

| 情況 | 行為 |
| --- | --- |
| `prompt` 的 `busy` 是 `Reject`，session 正在跑 turn | 回傳 `SessionBusy`，跟第一版一樣。`cli-run` 用這一種 |
| `prompt` 的 `busy` 是 `Queue` 或 `Steer`，session 沒有在跑 turn | 馬上開始一個 turn，回傳 `Turn` |
| 排隊的 `prompt` 重送同一個 `RequestKey` | 還排著就回傳同一個 `QueuedId`；已經變成 turn 就回傳那個 `TurnId`；已經被退回就回傳 `Unqueued` |
| 佇列滿了，建議 32 則 | 回傳 `QueueFull`，不寫任何事件 |
| `unqueue` 時那一則已經不在佇列裡 | 回傳成功 |
| `rename_session`、`set_archived`、`set_mode` 時 session 正在跑 turn | 照常執行。這三個事件不影響送給模型的內容 |
| `delete_session` 時它或它的子 session 正在跑 turn | 回傳 `SessionBusy` |
| `delete_session` 的對象不存在 | 回傳成功，所以可以重送 |
| 對子 session 用 `delete_session` 或 `set_archived` | 回傳 `SessionClosed`。子 session 跟著父 session |
| 訂閱一個刪掉的 session | 回傳 `NotFound`。已經開著的訂閱以 `Reset` 結束 |
| `set_model` 帶了模型沒有的強度 | 回傳 `InvalidEffort` |
| `respond` 要記住的規則不在請求的 `offers` 裡 | 回傳 `InvalidAnswer` |

## 排隊和插話

步驟 6。Turn 進行中送出的訊息不再只能被拒絕。佇列在 agent 這一端，存在 log 裡，所以視窗關掉或斷線時它照樣往下走。

```rust
pub enum WhenBusy {
    Reject, // 回傳 `SessionBusy`，跟第一版一樣
    Queue,  // 等這個 turn 完成，再用它開下一個 turn
    Steer,  // 在這個 turn 裡，下一次呼叫模型之前放進對話
}

pub enum Prompted {
    Turn(TurnId),
    Queued(QueuedId),
}
```

- Session 沒有在跑 turn 時，三種都馬上開始一個 turn。
- `Queue` 寫入 `InputQueued`。Turn 完成之後，agent 拿最早的一則開下一個 turn：`UserMessage` 帶著它的 `QueuedId`，`TurnStarted` 帶著它原本的 `RequestKey`。
- `Steer` 也寫入 `InputQueued`。Loop 寫完一輪 `ToolResult`、下一次呼叫模型之前，把插話的輸入依序寫成 `UserMessage`，turn 繼續。模型這一輪沒有 tool call、turn 就要完成時，還沒用掉的插話當成排隊的處理。
- 插話不打斷正在執行的 tool，也不打斷正在產生的回覆。要馬上停下來用 `cancel`。
- `unqueue` 寫入 `InputUnqueued`。改一則排著的訊息就是拿掉再送一次，把排隊改成插話也一樣。
- Turn 以取消或失敗結束時，排著的輸入全部退回：每一則一筆 `InputUnqueued`，原因是 turn 停了，跟 `TurnEnded` 在同一批裡寫入。Agent 不自動開下一個 turn，由使用者決定要不要再送。
- 這是 [log 的不變式](#log-的不變式)多出來的一條：turn 取消或失敗之後，沒有還排著的輸入。Process 中途死掉時由啟動時的補救補上。
- 佇列的狀態從 log 推導：有 `InputQueued`、還沒有對應的 `UserMessage` 或 `InputUnqueued` 的，就是還排著。
- 每一則的大小上限跟 `prompt` 一樣。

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

第一版實作到這裡：contract 有這些欄位和事件，`agent-default` 支援多個 session 同時跑。把「呼叫另一個 agent」包成 tool 的插件，以及 agent 樹的畫面，不在第一版；它們排在步驟 8，見[子 agent](#子-agent)。父 turn 結束後還能繼續對話的子 agent 不在這八步裡，到時候要改協定。

## Agent 定義

Agent 定義由插件註冊，或由使用者寫在[檔案裡](#自訂-role)。不寫在 profile 裡。

```rust
pub trait AgentRegistry: Send + Sync {
    /// 註冊者的 scope 結束時自動移除。
    fn register(&self, ctx: &Context, def: AgentDef) -> Result<()>;
    fn list(&self) -> Vec<AgentInfo>;
    /// 一個 session 在 `cwd` 用的定義：插件的、專案檔的、設定目錄檔的。
    fn resolve(&self, id: &AgentId, cwd: &Path) -> Option<AgentDef>;
    /// 一個 session 在 `cwd` 可以指派的定義，照 id 排。
    fn list_at(&self, cwd: &Path) -> Vec<AgentDef>;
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
- `tool-task` 註冊唯讀的 `explore`，`js-host` 註冊用來[開發插件的 `creative`](plugins.md#用-creative-開發插件)。七個插件管理工具只供 `creative` 直接呼叫。`creative` 無法呼叫 `shell`、`shell_*`、`run_script` 和 `task`。模型可見的工具清單和 registry 在呼叫前後的名稱檢查都套用這個限制。
- 其他插件在 `apply` 裡註冊自己的定義。註冊照 [registry 的形狀](contracts.md#registry)，不用自己登記撤銷。
- 插件卸載時，用它的 agent 定義的 session 會被取消目前的 turn。它掛在 `context.build` 和 `tool.before` 上的 handler 也會跟著消失，讓 turn 在少了這些 handler 的情況下跑完並不安全。
- 定義不在的期間，這些 session 的 `prompt` 回傳 `AgentUnavailable`。定義回來後就能繼續對話。
- `AgentDef` 是純資料，所以 Rust 和 TS 插件都能註冊。
- `ToolFilter` 是一份 tool 名稱的允許清單，或「全部」。
- 需要改變 loop 行為的 agent，由同一個插件監聽 `context.build` 和 `tool.before`，再依事件上的 `agent` 決定要不要介入。
- `AgentService::list_agents` 回傳插件註冊的定義和設定目錄的 role；定義沒指定模型時，回報伺服器的 `default_model`。專案的 role 要看目錄，不在這份清單裡。

### 自訂 role

角色是使用者寫的檔案，給 `task` 把工作交給另一個 agent 用；新的 session 還是用 `default`（唯一的例外是 `creative` 的 command，見 [ui.md](ui.md#視窗的設定和狀態)）。

- 位置：設定目錄的 `agents/<id>.md`，和 repo 根目錄的 `.mh/agents/<id>.md`。repo 的根目錄是從 `cwd` 往上找第一個有 `.git` 的目錄；不在 repo 裡時就是 `cwd` 自己。
- 格式：`+++` 包住的 TOML frontmatter，下面是 system prompt。`description` 和 prompt 必填而且不能是空的；`model` 選填，是 `provider/model`；`tools` 選填，是 tool 名稱的清單，省略表示全部，`[]` 表示沒有。不認識的欄位是錯誤。
- 檔名去掉 `.md` 就是 id。只能用 1 到 64 個 ASCII 英數字、`-` 和 `_`，第一個字元是英數字。
- 優先順序：插件註冊的定義、專案的檔案、設定目錄的檔案。和插件同名的檔案被忽略；專案的 role 蓋過設定目錄的。讀不進來的檔案跳過並記 warning。
- Session 建立時（以及啟動時讀回既有的 session 時）解析一次，放在 session 上。之後改檔案，對新的 session 生效；`task` 開的子 session 每次都是新的。
- `AgentRegistry::resolve` 和 `list_at` 照 session 的 `cwd` 找檔案。專案的 role 只在那個 repo 的 session 裡看得到。
- 設定目錄的 role 可以用 `AgentService::list_roles` 讀（連同讀不進來的檔案和可用的 tool 清單）、`save_role` 寫回 `agents/<id>.md`、`delete_role` 刪除。插件註冊的 id 不能寫成 role；`tools` 裡不存在的 tool 也拒絕。專案的 role 只用手改檔。
- `RoleInfo` 是檔案裡的資料：`id`、`description`、`model`、`tools`、`prompt`。寫檔是原子性的（暫存檔加改名，0600，目錄 0700），跟 `rules.json` 一樣。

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

步驟 6 到 8 加的事件，以及原本的事件多帶的東西：

| 事件 | 類別 | 內容 | 步驟 |
| --- | --- | --- | --- |
| `SessionRenamed` | Durable | 新的標題，或改回第一則訊息的開頭；另外記下是使用者還是模型改的 | 6 |
| `SessionArchived` | Durable | 封存，或從封存還原 | 6 |
| `ModeChanged` | Durable | `set_mode` 之後的模式 | 6 |
| `InputQueued` | Durable | 排著的輸入、它的 `QueuedId` 和 `RequestKey`，以及是排隊還是插話 | 6 |
| `InputUnqueued` | Durable | 哪一則被退回，以及原因：使用者拿掉，或 turn 停了 | 6 |
| `ReasoningDelta` | Live | 推理摘要的片段，識別的方式跟 `AssistantDelta` 一樣 | 6 |
| `Retrying` | Live | 模型呼叫失敗、正要重試：原因和要等多久 | 6 |
| `QuestionAsked` | Durable | 問題、選項，以及發起它的 tool call | 8 |
| `QuestionAnswered` | Durable | 使用者的回答，或跳過 | 8 |
| `SessionCreated` | Durable | 多了推理強度、模式；步驟 7 多了 `project`；步驟 8 多了從哪裡 fork 來 | 6 到 8 |
| `UserMessage` | Durable | 從佇列來的多帶 `QueuedId`；步驟 8 多了圖片 | 6、8 |
| `ModelChanged` | Durable | 多了推理強度 | 6 |
| `AssistantMessage` | Durable | 推理區塊多帶一份看得懂的摘要 | 6 |
| `ApprovalRequested` | Durable | 多了 `offers`：這次可以記住哪些規則 | 6 |
| `ApprovalResolved` | Durable | 記下整個答案，包括要記住的規則和拒絕的說明 | 6 |
| `Compacted` | Durable | 摘要，以及它涵蓋到哪一個 `seq` | 8 |

`seq` 從 1 開始。`after: None` 表示從頭，`after: Some(n)` 表示從 n+1 開始。

一個 turn 可能呼叫模型好幾次，每次產生一則回覆；一則回覆又可能因為重試而重來。所以 `AssistantDelta` 帶三個值：第幾則回覆、第幾次嘗試、這次嘗試裡的位移。重試時嘗試次數加一，位移從 0 重來；client 收到較新的嘗試，就丟掉這則回覆已經顯示的文字。

步驟 6 起，重試的那一刻送出的是 `Retrying`，它帶著下一次嘗試的編號，client 收到就丟掉文字和推理。之前在這裡送的是一則空的 `AssistantDelta`，現在不送了。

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
| `turn.end` | 通知 | `agent-default` | 步驟 7：session、agent、turn 和結果。[快照](workspace.md#快照)用它 |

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
- 一則回覆裡有多個 tool call 時，第一版依序執行，不並發。步驟 8 起，宣告自己能並發的 tool 例外，見[子 agent](#子-agent)。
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

## MCP 工具

選用的 `tool-mcp` 從可信 profile 啟動本機 stdio server。外部工具名為 `mcp__<server>__<tool>`，不並行，固定 `Effect::Any`，不採信自稱唯讀的註記；沿用 `ToolRegistry`、模式和核准規則。`explore`、`creative` 及暫存 JS 插件不增加這項能力。取消或逾時不保證外部副作用已回滾，不能自動重送。見[設定與限制](execution.md#b-接入-mcp-工具p0本機-stdio-已實作)。

## 背景命令

`tool-shell` 另有一組本機的背景命令工具，預設關閉。Profile 要在 `[plugin.tool-shell]` 寫 `background = true` 才註冊；`mh run` 永遠不提供，因為它只跑一個 prompt 就結束。唯讀的 `explore` 沒有這四個工具。

| Tool | 效果 | 做什麼 |
| --- | --- | --- |
| `shell_start(command, timeout)` | 有副作用 | 在 session 的 `cwd` 用 `/bin/sh -c` 啟動命令，放進自己的 process group。立刻回傳 `job <id>: running`，不代表服務已就緒。 |
| `shell_jobs()` | 無 | 列出這個 session 還留著的工作：id、狀態、期限、輸出位元組數、目錄和命令。模型在對話被壓縮後靠它找回工作。 |
| `shell_read(id, cursor)` | 無 | 從 cursor 讀最多 32 KiB 的輸出，回傳下一個 cursor、被丟掉多少 bytes、是否還有更多，以及已知的退出原因。 |
| `shell_stop(id)` | 有副作用 | 停止一個工作並等到 process 結束。已經結束的工作維持原本的狀態，重複呼叫得到同一個狀態。 |

- 啟動和停止都走一般的 `tool.before` 核准。`shell_start` 的核准卡片寫明這是背景命令、在哪個目錄、最多跑多久。規則比對用 tool 名稱，所以以前對前景 `shell` 記下的命令開頭規則不會放行 `shell_start`；模型要求停止也要核准，使用者從視窗或 service 停止不需要模型同意。
- 工作的 id 是新的 UUID，不重用；操作只吃 session 和 job id，不接受 pid。所有操作都在執行端核對 session，fork 和子 session 不繼承控制權。`ShellJobs` 是 `contracts/tools` 的本地 service，由 `tool-shell` 提供；`tools.jobs` 是它在 RPC 的名字。
- 狀態是啟動中、執行中、已結束，終態只寫一次。結束的原因分得出正常退出、非零退出、被信號結束、啟動失敗、停止、逾時、中斷（刪除 session、卸載插件、正常關閉）和重啟後無法確認的未知。啟動失敗的工作不佔同時執行的名額；重複停止回傳原本的終態。
- 成功回傳 id 之前取消（例如 turn 被取消，future 被丟掉），process group 被殺掉、工作被忘掉。id 交給模型之後，工作屬於 session：turn 結束或取消都不停止它。刪除 session、卸載 `tool-shell` 或正常關閉 runtime 時停止該 session 的工作並等到 process 回收。`agent-default` 刪除 session 時發出 `session.deleted`，`tool-shell` 和 `tools-core` 各自清理工作與截斷的輸出。
- 初值：每個 session 同時 3 個、每個 runtime 12 個、預設 30 分鐘、上限 2 小時、每份輸出只留最後 1 MiB、一次讀最多 32 KiB、每個 session 留最近 10 個已結束的工作、整個 runtime 的輸出緩衝上限 64 MiB。輸出持續排空，不會塞住 pipe；執行中也能讀。
- 正常關閉時還在執行的工作會停止並記成中斷。重啟後不接管舊的 process：資料目錄的 `shell-jobs.json` 只記工作、不記 pid；上次執行中或沒寫完結束原因的工作在下次啟動標成 `unknown`，不會被殺，也不會被當成自己的 process。
- 不能保證回收的情形：
  - Runtime 被強制殺掉（`SIGKILL`、crash 或斷電）時，它啟動的命令還會繼續跑。mh 下次啟動不知道哪些 pid 屬於它，所以不嘗試殺掉，只把記錄標成未知。使用者要自己找出並結束那些 process。
  - 子程序自己離開 process group（例如用 `setsid`）時，group kill 碰不到它。Shell 結束後工作標成已結束，但那個子程序可能還在跑，也可能還占著連接埠或 pipe；mh 無法確認它消失，也不會再報告它的輸出。
  - 停止後等 shell 被回收最多 10 秒；等不到時工作仍標成停止，log 會寫警告，mh 不保證 process 消失。

## Agent 這一層的其他 contract

| Contract | 職責 | 第一版的實作 |
| --- | --- | --- |
| `Llm` | 把訊息和 tool 定義送給模型，文字邊收邊送進 sink，最後回傳整則回覆 | `llm-core` 加三個協定插件 |
| `ToolRegistry` | 註冊和列出 tool；執行一次完整的 tool 呼叫 | `tools-core`，另有檔案和 shell 兩個 tool 插件 |
| `SessionStore` | 寫入和讀取事件 log | `session-sqlite` |
| `AgentRegistry` | 註冊 agent 定義、列出[自訂 role](#自訂-role)，以及照目錄找定義 | 由 `agent-default` 提供 |
| `Approvals` | 寫入核准請求，等使用者回答 | 由 `agent-default` 提供 |
| `Questions` | 步驟 8：寫入問題，等使用者回答，見[問使用者](#問使用者) | 由 `agent-default` 提供 |
| `ShellJobs` | 背景命令的列表、讀取、停止與訂閱，見[背景命令](#背景命令) | `tool-shell`；`rpc-client` 轉給 server |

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
    pub side_effect: bool, // 步驟 6 改成 `effect: Effect`，見「模式和記住的規則」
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
- 第一版的 auto mode 不內建。使用者寫一個插件，用預設的優先權監聽 `tool.before`，對自己放行的呼叫呼叫 `approve`，然後回傳 `Continue`。步驟 6 起 `approval-default` 自己有[模式和記住的規則](#模式和記住的規則)，這種插件照樣可以並存。
- 其他 handler 照常執行。`approval-default` 看到已經核准、而且雜湊跟目前的呼叫相符，就不再詢問；雜湊對不上就當成還沒核准。
- 整條 handler 跑完後，`tools-core` 檢查有副作用的呼叫：`approval` 必須是 `Approved`，而且雜湊跟最後的呼叫內容相符。對不上表示核准之後又有 handler 改寫了呼叫，這時拒絕執行。
- 沒有載入任何核准插件時，結果是全部拒絕，不是全部放行。
- Auto mode 插件可以用 Rust 或 TypeScript 寫，跟 `approval-default` 並存。

### 模式和記住的規則

步驟 6。主流的 app 讓使用者選一個模式，並且在核准時說「以後都可以」。mh 把這兩樣做成資料，判斷還是留給核准插件：

- 模式和記住的規則由 `agent-default` 保存，帶在 `tool.before` 上。
- 怎麼用它們由 `approval-default` 決定。換掉這個插件，就換掉了判斷的方式。

```rust
pub enum Mode {
    Ask,         // 有副作用的呼叫都問；跟第一版一樣
    AcceptEdits, // 只改 cwd 底下檔案的呼叫不問
    Full,        // 只有插件管理的變更會問
    Plan,        // 步驟 8：有副作用的呼叫全部拒絕
}

/// 取代 `ToolDef` 和 `ToolBefore` 的 `side_effect: bool`。
pub enum Effect {
    None,
    Files, // 只改 session 的 cwd 底下的檔案，例如 write_file 和 edit_file
    Any,   // 其他的，例如 shell
}

pub struct Rule {
    pub tool: String,
    /// 只有 `shell` 用：命令的開頭，例如 `cargo test`。
    pub prefix: Option<String>,
}

pub enum Answer {
    Approve { remember: Option<Remember> },
    /// `note` 會交給模型，當成拒絕的理由。
    Reject { note: Option<String> },
}

pub struct Remember {
    pub rule: Rule,       // 要是請求的 `offers` 裡的一條
    pub scope: RuleScope, // Session | Directory
}

pub struct ToolBefore {
    // 原本的欄位，`side_effect` 換成 `effect`，再加上：
    pub mode: Mode,
    pub rules: Arc<[Rule]>, // 這個 session 和它的目錄記住的規則
}
```

- 模式是 session 的狀態。`SessionOpts` 帶初始值，`set_mode` 寫入 `ModeChanged`。Turn 進行中也能改，下一個 `tool.before` 就用新的。
- `Approvals::request` 多一個參數 `offers`：這次可以記住哪些規則。它由發問的插件決定，寫進 `ApprovalRequested`，UI 替每一條顯示一顆按鈕。
- `approval-default` 給的 `offers`：`shell` 是命令的前兩個詞，其他的 tool 是 tool 本身，沒有 `prefix`。命令裡有 shell 的控制字元時不給。
  - 另外兩種命令也不給：第一個詞是會執行參數的程式，例如 `sh`、`bash`、`env`、`sudo`、`xargs`，不然 `sh -c` 這條規則等於全部放行；前兩個詞裡有引號、`$`、`=`、`*`、`?`、`~` 或反斜線，因為 shell 讀完之後它不是同一段文字。
- 使用者回答時可以選一條規則和它的範圍，`ApprovalResolved` 記下整個答案。
  - `Session`：只在這個 session 有效。它從 log 推導，不另外存。
  - `Directory`：這個目錄之後的 session 也有效。它存在 agent 那台機器資料目錄的 `rules.json`，鍵是 session 的 `project`，步驟 7 之前就是 `cwd`。
- `plugin_load`、`plugin_save`、`plugin_unload` 例外：`approval-default` 在 Plan 模式拒絕，其餘模式一律詢問，不接受其他 handler 的預先核准，也不提供可記住的規則。
- `approval-default` 遇到其他有副作用、還沒核准的呼叫時，依序看：
  1. 模式是 `Full`：核准。
  2. 模式是 `AcceptEdits`，而且 `effect` 是 `Files`：核准。
  3. 有一條規則相符：核准。
  4. 其餘的照原本的流程詢問。
- 規則相符的條件：tool 的名稱相同；有 `prefix` 時，命令要以它開頭，而且下一個字元是空白或命令的結尾。
- 命令裡有 `;`、`&`、`|`、`` ` ``、`$(`、`<`、`>` 或換行時，規則一律不相符。不然 `cargo test; rm -rf ~` 會被 `cargo test` 放行。
- 規則只看呼叫的內容，所以巢狀的呼叫也適用。核准之後又被改寫的呼叫，照樣由[雜湊](#tool-核准)擋下來。
- `Reject` 的 `note` 寫進錯誤的 `ToolResult`，模型看得到使用者要它改成怎麼做。
- `list_rules` 列出 `Directory` 範圍的規則，`remove_rule` 拿掉一條。視窗的 Permissions 那一頁用它們。
- 沒有載入核准插件時仍然全部拒絕，模式是 `Full` 也一樣：核准的是插件，不是模式。
- `Full` 模式下 `shell` 不再詢問，而它的環境變數裡可能有 API key，見[未決問題](decisions.md#未決問題)。
- `cli-run` 的 y 和 n 對應到沒有 `remember` 的 `Approve` 和沒有 `note` 的 `Reject`。
- JS 插件的 `sideEffect` 可以是 `true`、`false` 或 `"files"`，沒寫還是當成 `true`。`tool.before` 的事件多了 `mode` 和 `rules`。

## Provider 和 API key

步驟 6。視窗的 Models and accounts 那一頁要知道每個 provider 的狀態，也要能放進一把 key。

```rust
pub struct ProviderInfo {
    pub id: ProviderId,
    pub auth: AuthKind, // ApiKey | Siwc
    pub key: KeySource, // Env | File | None；用 siwc 的 provider 是 None
}
```

- `list_providers` 回傳 `llm-core` 的 provider 表裡的每一個。登入的狀態還是問 [`AuthService::status`](llm-auth.md#在-server-上登入)。
- `set_api_key` 把 key 寫進那台機器設定目錄的 `keys/<provider>`，權限 `0600`；`None` 是刪掉這個檔案。Key 每次請求都重讀，所以不用重啟。
- `list_providers` 用 `Env` 表示 key 來自行程的環境變數或設定目錄的 [`.env`](profiles.md#api-金鑰)。兩者都沒有 key 時才用 `keys/<provider>`，來源顯示為 `File`。
- 這兩個呼叫由 `agent-default` 轉給 `Llm`，跟 `list_models` 一樣，`Llm` 多兩個對應的方法。
- Key 會經過遠端連線，所以 `rpc-server` 預設只接受從 loopback 來的 `set_api_key`，規則跟 [`import`](llm-auth.md#在-server-上登入) 一樣。
- Key 不寫進 log，也不出現在任何回傳值裡。

## 步驟 8 的能力

這一節都排在步驟 8，還沒實作。

### 圖片

```rust
pub struct Image {
    pub media_type: String, // image/png、image/jpeg、image/gif、image/webp
    pub data: String,       // base64
}
```

- `UserInput` 多一個 `images`。圖片跟文字一起寫進 `UserMessage`，所以它也算在 `prompt` 的 4 MB 上限裡。
- 只收圖片。其他的檔案用 `@` 給路徑，讓模型自己用 tool 讀。
- `ModelInfo` 的 `images` 是模型收的圖片 media type，來源是 gateway 的 `modalities.input` 或 Codex 的 `input_modalities`。`image` 代表 PNG、JPEG、GIF 和 WebP；具體的 MIME type 則原樣保留。未提供清單和明確不收圖片會顯示不同訊息，兩者都不送圖片。圖片的 media type 不在裡面時，`prompt` 回傳 `NoImages`，不寫任何事件。[實驗](milestones.md#圖片輸入的結果)看到不收的模型有的回 400、有的回空的回覆，所以不能等模型自己拒絕。
- Media type 由 agent 從內容開頭的位元組判斷，跟 client 給的不一樣時用判斷出來的。Messages 遇到標錯的會回 400。
- Session 中途換到不收圖片的模型時，歷史裡的圖片換成一行說明再送出。
- 排隊和插話的輸入也可以帶圖片。
- 三種協定各怎麼送，見[圖片輸入的實驗](milestones.md#開工前的實驗)。

### 問使用者

```rust
/// Local，由 agent-default 提供。形狀跟 Approvals 一樣。
#[async_trait]
pub trait Questions: Send + Sync {
    /// 寫入 `QuestionAsked`，等使用者用 `answer` 回答，再寫入 `QuestionAnswered`。
    async fn ask(&self, cx: &ToolCx, question: Question) -> Result<Reply>;
}

pub struct Question {
    pub text: String,
    pub options: Vec<QuestionOption>, // 可以是空的，那就只能打字回答
    pub multiple: bool,
}

pub enum Reply {
    Options(Vec<usize>),
    Text(String),
    Skipped, // 使用者讓 agent 自己決定
}
```

- `tool-ask` 註冊 `ask_user`，沒有副作用。它呼叫 `Questions::ask`，把回答當成結果交給模型。
- 等回答時 session 的狀態是 `WaitingAnswer`。
- [不變式](#log-的不變式)多一條：每個 `QuestionAsked` 都有 `QuestionAnswered`。Turn 在有回答之前結束時補上 `Skipped`，`ask` 回傳錯誤。
- `answer` 重送的規則跟 `respond` 一樣：回答相同就回傳成功，不同就回傳 `AlreadyAnswered`，帶著原本的回答。
- `cli-run` 在 stdin 是 TTY 時印出問題和選項，再讀一行；不是 TTY 就回答 `Skipped`。

### 計畫

`tool-plan` 註冊兩個 tool，都沒有副作用：

- `update_plan`：參數是整份清單，每一項有文字和狀態（待辦、進行中、完成）。UI 從最後一次呼叫的參數畫出目前的計畫，不需要新的事件。
- `propose_plan`：參數是計畫的文字。它用 `Questions::ask` 問使用者接下來怎麼做，選項固定是三個：開始並且每次都問、開始並且不問檔案的修改、繼續計畫。

計畫模式是第四種[模式](#模式和記住的規則) `Plan`：

- 這個模式下 `approval-default` 拒絕所有有副作用的呼叫，理由寫明現在是計畫模式，模型才知道原因。
- `tool-plan` 監聽 `context.build`，模式是 `Plan` 時在尾端加一段說明：先讀、先問，最後用 `propose_plan` 提出計畫。
- 使用者選了開始，`tool-plan` 用 `set_mode` 把模式改成 `Ask` 或 `AcceptEdits`，再回傳結果。同一個 turn 接著做。
- 計畫模式不是另一個 agent 定義。Session 屬於一個定義，換定義就要開新的 session，計畫讀到的東西帶不過去。

### 子 agent

- `tool-task` 註冊 `task`，參數是 agent 定義的 id 和交給它的文字。它照[多 agent](#多-agent) 的做法開一個子 session、`prompt`、等它的 `TurnEnded`，把最後一則回覆的文字當成結果。
- `task` 的說明不點名定義。模型在每個請求的最後看到可以指派的 agent 清單（`id: description`），由 `tool-task` 在 `context.build` 加，只在該 session 的 agent 允許 `task` 時。清單是 `AgentRegistry::list_at` 的結果，所以包含[自訂 role](#自訂-role)。
- `task` 的 `effect` 是 `None`。它自己不改東西，子 session 裡的呼叫各自走核准。
- 它另外註冊一個 agent 定義 `explore`，只能用唯讀的 tool，給「找出某個東西在哪裡」這種工作。
- 子 session 用父 session 的 `cwd` 和當時的模式。定義沒有指定模型時，也用父 session 的模型。
- 子 session 裡呼叫 `task` 回傳錯誤，所以只有一層。
- 子 session 的核准請求和問題寫在它自己的 log 裡。父 session 的 `state` 還是 `Running`，視窗要從子 session 看出有東西在等使用者。
- Tool 可以宣告自己能並發：`ToolDef` 多一個 `concurrent`。一則回覆裡相鄰的、能並發的呼叫同時執行，其餘的還是照順序。`ToolResult` 照完成的順序寫入。第一個這樣宣告的是 `task`。

### 搜尋的 tool

- `tool-fs` 加 `grep`（用 regex 找內容）和 `glob`（用樣式找檔名）。兩個都沒有副作用，受到跟 `read_file` 一樣的[路徑限制](#預設的-agent-loop)。
- 照 `.gitignore` 略過。結果太多時照 tool 輸出的上限截斷。

### 網頁工具

`tool-web` 提供以下兩個可並發的工具。[設定方式](profiles.md#網頁搜尋)包括金鑰與各家原生搜尋的開關。兩個工具都會把查詢或網址送出機器，因此採用 `Effect::Any`，沿用 [Tool 核准](#tool-核准) 的規則。回傳的網頁內容會標明為不可信的外部資料。

- `web_search({query, count?})` 送出最多 400 個字元的查詢，回傳標題、網址和摘要。預設 5 筆，最多 10 筆。
- `web_fetch({url})` 讀取公開 HTTP 或 HTTPS 網址，從靜態 HTML 擷取文字，也能讀取純文字與 JSON。內容以 UTF-8 解讀，不執行網頁的 JavaScript。最多 20 秒、5 次轉址、下載 2 MiB、回傳 32 KiB。拒絕含帳密的網址、本機和私有位址。連線直接使用檢查過的 DNS 結果，每次轉址都重新檢查。

### 指示檔

- `agent-instructions` 監聽 `context.build`，把指示檔的內容放在訊息的最前面，是一則使用者訊息，不是 system prompt。
- 讀的是 `AGENTS.md`：mh 設定目錄裡的一份，以及從 repo 的根目錄到 session 的 `cwd` 每一層的。不在 repo 裡時只讀 `cwd` 那一層。順序由外到內。
- 每次 `context.build` 都重讀。檔案沒變時前綴一樣，prompt cache 照樣有效；檔案變了就失效一次。這是[改前面的代價](#預設的-agent-loop)，這裡接受。
- 合計最多 64 KB（建議值），超過就截斷，並在尾端說明。
- 它直接讀檔，不經過 `tool-fs`，因為設定目錄和 `cwd` 上層的目錄都在 `tool-fs` 的範圍之外。
- 子 session 拿到同一份。

### 壓縮

- `Compacted` 帶兩樣東西：摘要，以及它涵蓋到哪一個 `seq`。Log 不刪也不改。
- `agent-default` 從最後一筆 `Compacted` 開始組訊息：先是摘要，再是它之後的事件。更早的事件不送給模型，但訂閱的 client 照樣收得到，所以畫面上的歷史是完整的。
- 涵蓋的範圍停在一筆 `ToolResult` 或 `TurnEnded` 之後，不會切在一則回覆和它的 tool 結果中間。
- 摘要由一次模型呼叫產生，用 `agent-default` 設定的 `small_model`；沒有設就用 session 的模型。
- 一次模型呼叫回報的 input 超過 context 上限的 80%（建議值）時，在下一次呼叫之前自動壓縮。
- `compact` 是手動的入口。Session 正在跑 turn 時回傳 `SessionBusy`。
- 壓縮之後，之前的推理區塊都不再送出。
- 產生摘要的呼叫失敗時不寫 `Compacted`，turn 照常繼續。真的超過上限時，turn 因為 provider 的錯誤而失敗。

### Fork

- `fork_session` 開一個新的 session，把 `at` 之前的事件複製過去，包括 `at` 那一筆。`at` 不是 `TurnEnded` 時回傳錯誤。
- 新 session 的 `SessionCreated` 記下它從哪個 session 的哪個 `seq` 來。複製的事件內容不變，`seq` 重新編。
- 兩邊之後互不影響。還排著的輸入不複製。子 session 也不複製，複製過來的 `ChildSessionStarted` 指的還是原本那個。
- `key` 讓重送的請求不會多出一個 session，跟 `create_session` 一樣。
- 「改了再送」就是 fork：分叉在那一則訊息前面的 `TurnEnded`，再對新的 session `prompt`。mh 不截斷 log，原本的對話還在。
- Fork 不動檔案。要連檔案一起回到那個時候，另外用[還原檔案](workspace.md#還原檔案)。
- 複製過去的推理區塊照[原本的規則](llm-auth.md#llm-provider)送回。換了 session 之後 provider 還收不收，要實測。

### 搜尋

- `search` 在所有 session 的 `UserMessage` 和 `AssistantMessage` 的文字裡找，回傳 session、`seq`、時間、是誰說的，以及前後的一小段文字。結果由新到舊，一頁最多 50 筆。Tool 的參數和結果、推理的摘要都不算訊息的文字。
- 查詢用空白分成幾個詞，每個詞都要出現，順序不限。一個詞可以在句子或另一個詞的中間，不分大小寫。超過 1024 bytes 的查詢回傳 `TooLarge`，只有空白的查詢什麼都找不到。
- 索引是 `session-sqlite` 裡的全文索引（FTS5），跟事件在同一個交易裡寫入。`SessionStore` 不認識事件的型別，所以 `NewEvent` 多一個欄位 `text`，由寫入的人交代哪一段文字要進索引；`SessionEvent::to_new` 是唯一寫它的地方。
- 斷詞用 trigram，因為預設的斷詞找不到中文句子中間的詞。Trigram 的索引查不了少於三個字的詞，中文的詞又大多是兩個字，所以這種詞改成把每一段文字比對一遍。十萬則訊息時最慢是 34 ms，數字在[里程碑](milestones.md#8-agent-的能力)。
- 舊的資料庫在升級時補建索引，照[版本](contracts.md#版本)的規則是一次 migration：資料庫的版本從 1 變成 2，舊的 mh 打不開新的資料庫。Migration 裡自己寫著版本 1 的訊息長什麼樣子，之後事件的型別改了，它也不跟著變。
- 刪掉的 session 從索引拿掉，跟刪事件在同一個交易裡。封存的還找得到。Fork 複製過去的訊息也在索引裡。
- 游標是索引裡的位置，只有給出它的那個 agent 看得懂。

### 標題

- 第一個 turn 完成之後，`agent-default` 用 `small_model` 產生一個標題，寫入 `SessionRenamed`，來源記成模型。
- 沒有設 `small_model` 時不做，標題還是第一則訊息的開頭。
- 使用者改過名的 session 不再自動改。
- 這次呼叫失敗就算了，不重試。
