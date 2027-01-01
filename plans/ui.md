# UI

GUI 也是插件：`ui-shell` 開視窗並管理 slot，其他 UI 插件把自己的貢獻放進 slot。Agent 端的插件碰不到 `ui-shell`，它們的 Command、StatusItem 和 Panel 透過 `UiRegistry` 送過來。UI contract 不含任何 GUI 框架的型別，gpui 的型別只出現在 `ui-native-api` 和名稱以 ui- 開頭的插件裡。

步驟 4 做的是三個 slot 的骨架。[視窗的版面](#視窗的版面)到[步驟 6 到 8 的 UI 插件](#步驟-6-到-8-的-ui-插件)這四節是 [2026-12-30 重新設計](decisions.md#2026-12-30-重新設計-gui-之後)之後的規格。標了步驟 6 的部分做了，跟這裡寫的不一樣的地方列在[步驟 6 的結果](milestones.md#6-視窗和對話)；標了步驟 7 和 8 的還沒實作。

## Slot

```text
window
├── titlebar
├── sidebar.left
├── workspace.tabs
├── sidebar.right
├── panel.bottom
├── statusbar
└── settings        （步驟 6）
```

Slot 是一個 enum，第一版只有前六個，步驟 6 加上放設定頁的 `settings`。插件不能宣告新的 slot。

```rust
/// 在 contracts/ui。給 client 端的插件加 Command、StatusItem 和 Panel。
pub trait UiShell: Send + Sync {
    /// 註冊者的 scope 結束時自動移除。
    fn contribute(&self, ctx: &Context, item: DataContribution, on_action: OnAction)
        -> Result<ContributionId>;
    /// 提早移除。
    fn remove(&self, id: &ContributionId);

    /// 短暫顯示一段文字。
    fn notify(&self, text: String);

    /// 使用者正在看的 session。None 是還沒建立的新 session。
    fn session(&self) -> watch::Receiver<Option<SessionId>>;
    fn show_session(&self, session: Option<SessionId>);

    /// 下一個新 session 的模型和強度，見[視窗的設定和狀態](#視窗的設定和狀態)。
    fn model(&self) -> watch::Receiver<ModelChoice>;
    fn set_model(&self, choice: ModelChoice);

    /// 步驟 8：顯示一個 session，並且讓其中一則訊息在畫面上。`seq` 是那則訊息的事件。
    fn show_message(&self, session: SessionId, seq: Seq);
    /// 給顯示對話的插件：之後每一次 `show_message` 的參數。
    fn shown_messages(&self) -> broadcast::Receiver<(SessionId, Seq)>;

    /// A3：打開 Tasks 面板並把這個[背景命令](agent.md#背景命令)標出來。
    fn show_job(&self, job: String);
    /// 給顯示背景命令的插件：之後每一次 `show_job` 的 id。
    fn shown_jobs(&self) -> broadcast::Receiver<String>;
}

/// 成功時可以有一段給使用者看的文字，失敗時是原因。
pub type OnAction = Callback<Action, Result<Option<String>, String>>;

/// 在 ui-native-api，因為參數是 gpui 的型別。給 in-tree 的畫面插件放 View。
pub trait ViewHost: Send + Sync {
    /// 註冊者的 scope 結束時自動移除。
    fn add_view(&self, ctx: &Context, slot: Slot, view: ViewFactory)
        -> Result<ContributionId>;
}
```

兩個 trait 都由 `ui-shell` 提供。註冊照 [registry 的形狀](contracts.md#registry)：插件卸載時，它的貢獻就從畫面上消失，不用自己登記撤銷。

- Panel 固定放在 `panel.bottom` 的分頁。StatusItem 一律放在 `statusbar`，Command 由 `ui-shell` 列出並綁上快捷鍵。從 `UiFeed` 來的項目也一樣。
- View 工廠不是 `Callback`：它要在 UI 執行緒上同步執行，參數是 gpui 的型別。它的收尾由 `ViewHost` 登記的撤銷負責，見[執行緒](#執行緒)。
- Action 透過 `on_action` 送回插件。結果由 `ui-shell` 顯示：成功的文字和錯誤都是短暫出現的通知。每個 Action 在自己的 task 裡跑，所以一個很久的登入不會擋住別的 Command。
- 使用者正在看哪一個 session 由 `ui-shell` 記住。`ui-sessions` 改它，`ui-chat` 和 `ui-status` 跟著它，這三個插件互相不認識。
- 快捷鍵寫成 `secondary-shift-l` 這種形式，`secondary` 在 macOS 是 Command，其他平台是 Ctrl。`ui-shell` 自己用掉兩個：`secondary-shift-p` 打開 Command 清單，`secondary-q` 結束程式。
- 兩個 Command 用同一個快捷鍵時，插件名稱的字典序排前面的生效，另一個記一筆警告。這樣結果不看啟動順序。Client 本機的 Command 一律優先於從 `UiFeed` 來的。

## 四種貢獻

| 種類 | 內容 | 誰能提供 | 從哪裡註冊 |
| --- | --- | --- | --- |
| View | 一塊原生畫面 | In-tree 的 Rust 插件 | `ViewHost` |
| Command | Id、標題、快捷鍵，觸發一個 Action | Rust 和 JS 插件 | Client 端用 `UiShell`，agent 端用 `UiRegistry` |
| StatusItem | 一段文字，可以附帶一個 Action | Rust 和 JS 插件 | 同上 |
| Panel | 標題與由上而下排列的元件 | Rust 和 JS 插件 | 同上 |

Panel 透過 [ui.addPanel](plugins.md) 或 `DataContribution::Panel` 註冊。插件宣告標題、文字、
分隔線和按鈕，`ui-shell` 依視窗主題繪製。更新保留原分頁，移除貢獻或卸載插件時關閉分頁。
按鈕把自己的 Action 送回面板所屬的插件。

Action 是可序列化的 id 加 JSON payload，再加上觸發時使用者正在看的 session id（可能沒有）。UI 把 Action 送回註冊它的插件。

## Agent 端插件的貢獻

Agent 端的插件，包括所有 JS 插件，可能跑在沒有視窗的 server 上。它們用 `UiRegistry` 註冊 Command、StatusItem 和 Panel，client 用 `UiFeed` 拿到內容並顯示。

```rust
/// Local。給 agent 端的插件用。
pub trait UiRegistry: Send + Sync {
    /// 註冊者的 scope 結束時自動移除。
    fn add(&self, ctx: &Context, item: DataContribution, on_action: OnAction)
        -> Result<ContributionId>;
    fn update(&self, id: &ContributionId, item: DataContribution) -> Result<(), UiError>;
    /// 提早移除。
    fn remove(&self, id: &ContributionId);
}

/// 可遠端。給 ui-shell 用。
#[async_trait]
pub trait UiFeed: Send + Sync {
    /// 先送一份完整的清單，之後每次改變再送一份完整的清單。
    async fn subscribe(&self) -> Result<BoxStream<Vec<Contribution>>, UiError>;
    async fn invoke(&self, id: ContributionId, action: Action) -> Result<Option<String>, UiError>;
}

pub enum DataContribution {
    Command(Command),
    StatusItem(StatusItem),
    Panel(Panel),
}
```

- 兩個 trait 都由 `contrib-core` 提供，它在 `desktop` 和 `server` 裡。`remote` 的 `UiFeed` 由 `rpc-client` 代理。
- `subscribe` 送整份清單，不送差異：項目不多，client 也不用自己合併，重連後拿到的第一份就是正確的。短時間內的好幾次改變可以合成一份。
- 每個項目都帶著註冊它的插件名稱，順序照插件名稱排。項目的 id 不會重複使用，所以斷線前的舊 id 不會變成另一個 Command。
- `ui-shell` 需要 `UiFeed`，把收到的項目跟本機的貢獻顯示在一起。所以 `desktop` 和 `remote` 走同一條路。
- Command 在哪裡註冊，就在哪裡執行。用 `UiRegistry` 註冊的在 agent 那一端執行；用 `UiShell` 註冊的在 client 執行，例如 `ui-auth` 的登入。
- 註冊照 [registry 的形狀](contracts.md#registry)，插件不用自己登記撤銷。JS 插件由 `js-host` 用它的子 scope 代為註冊。
- 插件卸載後才送到的 `invoke` 回傳「找不到」的錯誤。卸載時正在執行的 `on_action` 被取消，`invoke` 也回傳錯誤。
- StatusItem 是全域的，不分 session。所有連上的 client 看到的內容相同。

## 兩層 crate

- `contracts/ui`：`UiShell`、`UiRegistry`、`UiFeed`、slot key、貢獻的中繼資料、Action。沒有框架型別，所以 `server` 也能依賴它。
- `ui-native-api`：`ViewHost`、View 工廠的型別、把工作送到 UI 執行緒的 `UiThread`、啟動 gpui 的程式，以及[測試](#測試)用的 `Screen`。綁定 gpui。依賴它的只有 in-tree 的畫面插件、`ui-shell` 和 `mh-cli`。

`ViewHost` 是唯一不在 `contracts/` 底下的 contract，因為它的參數是 gpui 的型別。

## 執行緒

- gpui 的 app 迴圈佔住主執行緒，mh runtime 跑在背景的 tokio 執行緒上。
- App 迴圈由 `mh-cli` 啟動，活到 process 結束。Profile 裡有 `ui-shell` 時，`mh-cli` 的 `main` 先在背景啟動 tokio 和 `Runtime`，再呼叫 `ui-native-api` 的啟動函式；沒有 `ui-shell` 時不啟動 gpui。
- 啟動函式把 gpui 的結束方式設成 `QuitMode::Explicit`。預設值在 macOS 以外是最後一個視窗關掉就結束 app 迴圈，那樣 `ui-shell` 停用之後就沒有迴圈能再開視窗。
- `ui-shell` 的建構函式從 `mh-cli` 拿到 `UiThread`，用它把工作送到主執行緒。`ui-shell` 被 dispose 時只關掉視窗、放掉顯示伺服器的連線，app 迴圈還在，所以它可以再次啟用。
- `UiThread` 在 app 迴圈結束後回傳錯誤。這要 `ui-native-api` 自己記：gpui 結束時不執行也不丟掉還排著的工作，只等回覆的呼叫者會永遠等下去。所以啟動函式在迴圈結束時立一個旗標，`UiThread` 的每次呼叫同時等回覆和這個旗標。
- 啟動函式讓 gpui 以 headless 啟動，不連顯示伺服器。`ui-shell` 的 `apply` 才用 `App::request_windowing` 連上去，連不上就回傳錯誤；它的撤銷在關掉視窗之後切回 headless。不照 gpui 的預設一啟動就連，是因為那樣連不上時沒有錯誤可以處理：環境裡沒有顯示伺服器時 gpui 開出一個看不到的視窗，環境指到一個連不上的顯示伺服器時它在主執行緒 panic。
- GPUI Kit 在連上顯示伺服器之後才初始化。它一初始化就找字型，而 gpui 找不到任何一個預設字型時會 panic，沒有畫面的 server 常常沒有字型。`ui-native-api` 先檢查，缺字型時 `ui-shell` 的 `apply` 回傳錯誤，並列出需要哪些字型。
- 使用者關掉視窗時，`ui-shell` 透過建構時拿到的 channel 通知 `mh-cli`，由 `mh-cli` 呼叫 `Runtime::shutdown`。`shutdown` 回傳之後，`mh-cli` 才透過 `UiThread` 要求 gpui 結束。
- 結束前要做的事都放在要求 gpui 結束之前，不放在啟動函式回傳之後。在 Linux 上啟動函式會回傳；在 macOS 上 gpui 用 `[NSApp terminate:]` 結束，process 就停在那裡，exit code 一定是 0。Exit code 不是 0 時，`ui-native-api` 自己結束 process。
- UI 插件的 `apply` 在 runtime 這邊執行，把 View 工廠交給 `ViewHost`；工廠在 UI 執行緒上被呼叫。
- 插件的 scope 結束時，`ViewHost` 登記的撤銷會等主執行緒把 view 釋放才完成。所以 dispose 結束時 view 握著的 `Arc` 已經放掉，洩漏檢查不會誤報。
- 移除 view 的呼叫回傳時 view 還在，所以撤銷要等兩件事：先等 view 的釋放通知，再送一件空的工作到主執行緒並等它回來。gpui 在釋放通知回傳之後才 drop view 的狀態，而這發生在下一件工作執行之前。
- gpui 在下一次畫畫面時才放掉上一個畫面裡的 view，而被遮住或縮小的視窗不會自己畫。所以 `ui-shell` 移除 view 之後馬上畫一次，不然撤銷會等到使用者再看那個視窗。
- 註冊的順序是先把 view 或項目送到主執行緒，再登記撤銷。Scope 隨時可能結束，反過來做時，移除可能比加入先到，項目就永遠留在畫面上。
- View 在 gpui 的 executor 上開的 task 跟著 view 一起結束：`Task` 存在 view 的欄位裡，不 `detach`，view 被 drop 時它就被取消。View 以外的地方不用 gpui 的 executor 開 task；唯一的例外是 `ui-native-api` 自己，它用一個 task 接收 `UiThread` 送來的工作。
- View 只透過 `AgentService` 和事件訂閱拿資料，不碰其他插件的狀態。

## 第一版的 UI 插件

| 插件 | Slot | 內容 |
| --- | --- | --- |
| `ui-chat` | `workspace.tabs` | 對話、輸入框、核准提示 |
| `ui-sessions` | `sidebar.left` | Session 清單，用 `watch_sessions` 保持更新 |
| `ui-status` | `statusbar` | 模型、context 用量、花費、[遠端的連線狀態](remote.md#連線狀態) |
| `ui-auth` | — | 登入 Command，見[在 server 上登入](llm-auth.md#在-server-上登入) |

`ui-chat` 的行為：

- Enter 送出，Shift+Enter 換行。每個 session 各有自己的草稿，切換 session 和斷線都不會丟掉它。
- 送出時產生一個 [`RequestKey`](agent.md#agentservice)，重試用同一個 key。送不到時文字還在輸入框裡，錯誤顯示在輸入框上方。
- 新的 session 可以選工作目錄，選的是 agent 那台機器上的目錄：
  - 目錄是輸入框底下的一顆按鈕，點了打開一塊面板。面板最上面可以直接打路徑，打到一半時列出開頭相符的，Tab 補完第一個。隱藏的目錄要打了 `.` 才列出來。
  - 面板的左邊是正在看的目錄：點名稱進去，Up 回上一層。右邊是最近的 session 用過的 10 個目錄（建議值），點了就選定。右下角的「Use …」選定左邊正在看的這一個；在路徑那裡按 Enter 也一樣。
  - 空白就用 agent 的預設值，它顯示在空的欄位裡。Agent 沒有預設值時，欄位先填上一個 session 的目錄；一個 session 都沒有時直接打開面板，從家目錄開始。
  - 目錄不能用時，打好的訊息還在，改掉目錄再送一次就好。
- 已經開始的 session 顯示它的工作目錄，不能改。
- 核准請求顯示整份參數，按鈕是 Approve 和 Reject。
- 回覆和計畫用 Markdown 顯示。圖片可以內嵌（`data:`），也可以指向 session 工作目錄內的檔案。相對路徑、絕對路徑和 `file:` 網址都由[工作區](workspace.md#workspaceservice)讀取；遠端 session 讀的是 agent 那台機器上的檔案。載入失敗時顯示替代文字。
- 不下載網路圖片，也不給 gpui HTTP client，因為模型可以把對話的內容放進圖片的網址。

第一版只用到 `workspace.tabs`、`sidebar.left`、`statusbar` 三個 slot。其餘三個有定義，但沒有插件往裡面放東西。終端機和檔案樹的插件不在第一版，本機和遠端都一樣；它們排在步驟 7。

串流對話、markdown、diff 和終端機一律是原生元件。

## 視窗的版面

步驟 6 把視窗排成主流的樣子：三欄加一條底部面板，用的就是原本的六個 slot。

Mockup 在 [`mockups/`](mockups/)，每張有一個可以直接用瀏覽器打開的 HTML 和一張截圖。上面的文字和數字只是示意；跟這份 spec 不一樣的地方以 spec 為準。

| Mockup | 截圖 | 畫的是什麼 |
| --- | --- | --- |
| [main.html](mockups/main.html) | [main.png](mockups/main.png) | 主視窗：一個正在等核准的 session，右邊開著 Review |
| [new-session.html](mockups/new-session.html) | [new-session.png](mockups/new-session.png) | 新的 session：選機器、目錄、分支和 worktree |
| [transcript-states.html](mockups/transcript-states.html) | [transcript-states.png](mockups/transcript-states.png) | 對話裡的各種列：tool、核准、問題、計畫、子 session、失敗、turn 的結尾 |
| [settings.html](mockups/settings.html) | [settings.png](mockups/settings.png) | 設定的 Models and accounts 那一頁 |

![主視窗](mockups/main.png)

| Slot | 內容 | 插件 | 步驟 |
| --- | --- | --- | --- |
| `titlebar` | 側欄和面板的開關 | `ui-shell` | 6 |
| `titlebar` | 目錄和 session 的標題，點了改名，旁邊的箭頭是那個 session 的選單 | `ui-sessions` | 6 |
| `titlebar` | 分支和 worktree | `ui-review` | 7 |
| `sidebar.left` | Session 清單、搜尋、設定的入口 | `ui-sessions` | 6 |
| `workspace.tabs` | 對話和輸入框 | `ui-chat` | 6 |
| `sidebar.right` | Review：修改過的檔案和 diff | `ui-review` | 7 |
| `sidebar.right` | Files：檔案樹和檔案的內容 | `ui-files` | 7 |
| `sidebar.right` | Tasks：計畫、子 agent 和背景命令 | `ui-tasks` | 8 |
| `panel.bottom` | 終端機 | `ui-terminal` | 7 |
| `statusbar` | 連線、session 的狀態、模型、context、花費，以及插件的 StatusItem | `ui-status` | 6 |
| `settings` | 設定頁，見[視窗的設定和狀態](#視窗的設定和狀態) | 好幾個 | 6 |

- `sidebar.left`、`sidebar.right` 和 `panel.bottom` 可以收合，也可以拖邊界改大小。預設是左 264、右 440、底部 280 像素，可以拖到 200 到 640（建議值）。底部的面板一開始是收合的，因為它的高度是從對話那裡拿的；左右兩邊一開始是打開的。
- 一個 slot 有好幾個 view 時顯示成分頁，`workspace.tabs`、`sidebar.right` 和 `panel.bottom` 都一樣。沒有 view 的 slot 不佔位置，它的開關也不顯示。右側欄只有一個 view 時也有那一排，因為關掉它的按鈕在上面。
- 標題列左邊是左側欄的開關，右邊可以開關 Terminal。右側欄收起時，標題列也提供 Review 和 Files 的入口。打開後直接用側欄的分頁切換，分頁上顯示檔案數和增減行數。空間不夠時改用圖示，滑過去看完整資訊。
- 還沒建立的新 session 沒有檔案，也沒有修改，所以沒有右側欄，標題列的右邊也沒有開關。底部的面板還是可以用快捷鍵或 Command 打開，打開之後開關就在。
- 收合的狀態、大小和選中的分頁存在[視窗的狀態](#視窗的設定和狀態)裡。
- `ui-shell` 替每個可以收合的 slot 註冊一個 Command，預設的快捷鍵是 `secondary-b`（左）、`secondary-alt-b`（右）和 `secondary-j`（底部）。
- 視窗太窄時先收右側欄，再收左側欄。主動打開右側欄時，暫時讓出左側欄的位置。連兩欄都放不下時，右側欄的內容暫時佔用中間的空間。關掉後回到原本的版面。
- 版面用 GPUI Kit 的 `resizable` 和分頁元件，不自己寫。

分頁要有標題，所以 `add_view` 多一個參數。原本分頁上顯示的是插件的名稱。

```rust
/// 在 ui-native-api。
pub struct ViewInfo {
    /// 穩定的名稱，例如 `review`。別的插件用它叫出這個 view。
    pub name: String,
    /// 分頁上和設定頁的導覽裡顯示的文字。
    pub title: String,
    /// 只有 `settings` 用：這一頁歸在哪一組。
    pub group: Option<String>,
    /// 只有 `titlebar` 和 `statusbar` 用：排在右邊那一端。
    pub at_end: bool,
}

/// 一個 view 裡有多少東西，顯示在它的分頁和開關上：`Review · 3`、`Review +86 −12`。
pub struct Badge {
    pub count: usize,
    /// 增加和刪掉的行數。
    pub lines: Option<(usize, usize)>,
}

fn add_view(&self, ctx: &Context, slot: Slot, info: ViewInfo, view: ViewFactory)
    -> Result<ContributionId>;
/// `name` 是 `ViewInfo` 的那一個。View 不在畫面上也可以呼叫，從哪個執行緒都可以。
fn set_badge(&self, name: &str, badge: Badge);
```

UI 插件互相不認識，要配合時透過 `UiShell`：

```rust
/// 加在 UiShell 上。
/// 把 `name` 這個 view 所在的側欄或面板打開，切到它那一頁。沒有這個 view 時什麼都不做。
fn reveal(&self, name: &str);
/// 把一段內容交給輸入框，附在 `session` 的下一則訊息上。
fn insert(&self, session: Option<SessionId>, item: Insert);
fn inserts(&self) -> broadcast::Receiver<(Option<SessionId>, Insert)>;

/// 視窗列出的 Command，有改動就送一份全新的：視窗自己的在前，agent 的在後，跟 Command
/// 清單同一個順序。
fn commands(&self) -> watch::Receiver<Vec<Contribution>>;
/// 執行其中一個，跟清單上點一下一樣。已經不在清單上的話什麼都不做。
fn run_command(&self, id: &ContributionId);

pub enum Insert {
    Text(String),
    /// 步驟 7：一個檔案的路徑。
    File(PathBuf),
    /// 新 session 的工作目錄，`session` 是 `None`。清單上每個目錄的「+」用它。
    Directory(PathBuf),
    /// 步驟 7：Review 裡對某幾行的留言。
    Comment { path: PathBuf, lines: (u32, u32), text: String },
}
```

- `ui-chat` 的「Review changes」呼叫 `reveal("review")`，不用知道 `ui-review` 有沒有載入。
- `ui-review` 的留言、`ui-files` 的「加到對話」和 `ui-terminal` 選取的文字都走 `insert`。`ui-chat` 把它們顯示成輸入框上的小卡片，送出時轉成文字。
- `ui-chat` 的 `/` 從 `commands()` 拿到跟 Command 清單同一份的內容，選了之後用 `run_command` 執行。所以清單上有哪些 Command，它不用知道。

## 外觀

[Mockup](mockups/README.md) 記錄最初的三欄版面。現在的淺色主題用暖白和墨綠，深色主題用青灰和薄荷綠。顏色、字級和共用元件集中在 `ui-native-api` 的 `look`。要比對目前的外觀，用[測試](#測試)裡的 `screens` 畫出視窗。

- 顏色：`colors(cx)` 是一張有名字的表，淺色和深色各一份。元件庫自己畫的部分用同一個目錄的 `themes.json`，裡面是 `mh Light` 和 `mh Dark` 兩份主題。單元測試檢查兩邊的顏色一樣，以及每一種文字和它的底色的對比至少 4.5。
- 長度：mockup 上的 12 像素寫成 `u(12.)`。它是 rem，所以使用者改了字的大小，整個視窗一起放大。
- 元件：按鈕、輸入框、清單的一列、分段的開關、卡片、勾選框、設定頁的骨架等等。
- 正在跑的圓環有自己的時鐘，一秒轉大約 11 格，不用 gpui 的動畫：那個動畫每一個 frame 都要重畫，而一個 turn 可以跑一小時。系統要求減少動態效果時它不轉。
- 有焦點的元件換成深一點的邊框，不用元件庫那一圈粗的光暈，因為會捲動的區域會把它切掉。
- 滑過去才出現的按鈕是透明的，不是不畫，所以螢幕報讀器和鍵盤一直找得到它們。

比對時把視窗畫成圖片，內容跟 mockup 一樣，見[測試](#測試)。

## 視窗的設定和狀態

視窗自己的東西放在兩個檔案裡。它們都在 client 這一端，跟 agent 在哪一台機器無關。

| 檔案 | 內容 | 誰寫 |
| --- | --- | --- |
| 設定目錄的 `window.toml` | 外觀、快捷鍵、通知、模型選單要列哪些模型 | 設定頁；也可以用手改 |
| State 目錄的 `window.json` | 版面、每個 session 的草稿和看到哪裡、上次選的模型、強度和模式、最近用過的目錄 | `ui-shell` |

```rust
/// 加在 UiShell 上。
/// `window.toml` 的內容。設定頁改了之後會收到新的值。
fn prefs(&self) -> watch::Receiver<Prefs>;
/// 改設定並寫回 `window.toml`。設定頁用它，哪個插件的頁都一樣。
fn set_prefs(&self, prefs: Prefs);
/// `window.json` 裡 `key` 這一塊。一個插件用一個 key。
/// 步驟 7：每個 `place` 各有一份。
fn state(&self, key: &str) -> Option<serde_json::Value>;
fn set_state(&self, key: &str, value: serde_json::Value);
/// 步驟 7：視窗現在看的是哪一台機器，見[切換機器](remote.md#切換機器)。變了之後，有記
/// 東西的插件重讀自己的 state。
fn place(&self) -> watch::Receiver<String>;
/// 視窗怎麼稱呼那台機器：agent 在同一個 process 時是 `This Mac`，其他時候是 server 的名稱。
fn machine(&self) -> String;
```

- `window.toml` 裡不認識的欄位是錯誤，跟 [profile](profiles.md) 一樣。但它讀不了時視窗照常打開，用預設值，並顯示錯在哪一行，因為這個檔案是設定頁寫的。
- `window.json` 讀不了就當成沒有。寫入是原子性的，內容變了之後等 1 秒才寫（建議值）。
- 同一台機器開兩個視窗時，兩個檔案都是後寫的贏。
- 視窗記住上次選的模型、推理強度和模式。沒選模型時，直接顯示 `default` 定義的模型，沒有才用伺服器的 `default_model`；兩者都沒有就請使用者選模型。沒選強度、或模型不支援選過的強度時，預選 `medium`，沒有就用清單中的第一個支援等級。選單沒有 `Default` 項目。開新 session 時把選好的值帶在 `SessionOpts` 上，agent 是 `default`（`creative` 的 command 除外，見下）。`mh run` 的行為不變。
- 模型和強度有兩個地方可以改：輸入框底下，和 Models and accounts 那一頁。兩邊是同一個值，由 `ui-chat` 保存，透過 `UiShell` 的 `model` 互相看到。
- 外觀有跟著系統、淺色和深色三種，預設跟著系統。
- 改快捷鍵要一個穩定的名稱，所以 `Command` 多一個 `name`。`window.toml` 的 `[shortcuts]` 用它當 key；沒有 `name` 的 Command 不能改鍵。使用者設的快捷鍵優先於[衝突的規則](#slot)。
- Agent 那一端的設定，視窗能改的只有三樣：[API key](agent.md#provider-和-api-key)、[記住的核准規則](agent.md#模式和記住的規則)和[自訂 role](agent.md#自訂-role)，各有自己的呼叫。其餘的，例如插件清單、provider 和各種上限，還是改 profile 再重啟。mh 不做通用的設定寫回，因為插件的設定是[建構時拿到的](profiles.md)。

設定頁是 `settings` 這個 slot 裡的 view，一頁一個。`ui-shell` 畫外框：返回、搜尋，以及照 `group` 分組的導覽。打開設定時它蓋住其他六個 slot，快捷鍵是 `secondary-,`。

| 頁 | 插件 | 內容 | 步驟 |
| --- | --- | --- | --- |
| General | `ui-shell` | 啟動時要不要回到上次的 session；turn 進行中 Enter 是排隊還是插話 | 6 |
| Appearance | `ui-shell` | 主題、字的大小 | 6 |
| Keyboard shortcuts | `ui-shell` | 列出有 `name` 的 Command，可以搜尋和改鍵，標出衝突 | 6 |
| Notifications | `ui-shell` | 哪幾種事件要發[系統通知](#系統通知) | 6 |
| Models and accounts | `ui-auth` | 新 session 的模型和強度、每個 provider 的狀態、登入和登出、API key，以及模型選單要列哪些模型 | 6 |
| Permissions | `ui-chat` | 新 session 的模式、記住的規則 | 6 |
| Roles | `ui-auth` | 設定目錄的[role](agent.md#自訂-role)：列出、新增、編輯、刪除，以及讀不進來的檔案 | 8 |
| Archived sessions | `ui-sessions` | 列出、還原、刪除 | 6 |
| Connections | `ui-status` | 存下來的 server：新增、移除、切換 | 7 |
| Worktrees | `ui-review` | 列出 mh 開的 worktree，移除用不到的 | 7 |

- 每一頁的標題、說明和一列一列的設定用 `look::settings` 排，所以不同插件的頁長得一樣。跟 agent 那台機器有關的頁，標題旁邊寫著是哪一台。
- 導覽分三組：This window、The agent 和 Machines。搜尋比對頁的標題，因為外框不知道頁裡面有什麼。
- 頁是哪個插件的，就跟著那個插件。Profile 拿掉 `ui-auth` 時沒有 Models and accounts 這一頁，API key 就只能放進檔案。
- 停用和啟用插件還是 [`host-admin`](plugins.md#rust-插件) 的 Command，沒有自己的一頁。

## 系統通知

```rust
/// 加在 UiShell 上。
fn alert(&self, alert: Alert);

pub struct Alert {
    pub kind: AlertKind, // NeedsYou | Done | Failed
    pub session: SessionId,
    pub title: String,
    pub body: String,
}
```

- `ui-shell` 看情況處理一則 `Alert`：視窗不在前景時發系統通知；視窗在前景、但 `session` 不是正在看的那一個時，用視窗裡的通知；正在看那個 session 時什麼都不做。
- 點了系統通知，視窗回到前面並顯示那個 session。
- 發出 `Alert` 的是 `ui-sessions`。它用 `watch_sessions` 看得到每個 session 的狀態：開始等核准、turn 完成、turn 失敗。子 session 完成時不通知。
- 標題是 session 的標題，內文只說發生了什麼事，不帶對話的內容，因為通知會出現在鎖定畫面上。
- 每一種都可以在設定頁關掉。
- 設定頁的「Send a test」馬上發一則，視窗在前景時也發，不管上面的開關。點了它，視窗回到前面並說點擊有回來；系統發不出去時，視窗說出原因。
- Linux 上用 `notify-rust`，走 session bus 的 `org.freedesktop.Notifications`；沒有 bus 或沒有通知服務時馬上得到錯誤，退回視窗裡的通知，不是錯誤。
- macOS 上用 gpui 自己的系統通知，它走 `UNUserNotificationCenter`，名稱和圖示是 mh 的。這只在 [mh.app](profiles.md#macos-的-app) 裡才有；直接執行的 binary（例如 `cargo run`）退回視窗裡的通知。原本借 Terminal 的名義發，2026-12-31 拿掉了，`mac-notification-sys` 也一起拿掉。
- Linux 不用 gpui 的，雖然它底下也是 `notify-rust`：它送不出去時只寫 log，不會告訴 mh，就沒辦法退回視窗裡的通知。
- 第一次要發通知時，系統才問使用者要不要允許，那一則本身可能只進通知中心。使用者不允許時 gpui 不會說，mh 也就不知道，兩邊都不會出現通知。
- 每一則的 tag 都是新的 UUID，所以上一次執行留下來的通知被點到時，只會把 mh 帶到前面，不會跳到別的 session。

## 步驟 6 到 8 的 UI 插件

| 插件 | Slot | 內容 | 步驟 |
| --- | --- | --- | --- |
| `ui-sessions` | `sidebar.left`、`titlebar` | 分組的 session 清單、搜尋、改名、封存、刪除、系統通知 | 6 |
| `ui-chat` | `workspace.tabs` | 對話的各種列、核准卡片、輸入框和佇列 | 6 |
| `ui-status` | `statusbar` | 多了 session 的狀態和花費 | 6 |
| `ui-auth` | `settings` | Models and accounts 那一頁 | 6 |
| `ui-review` | `sidebar.right`、`titlebar` | 修改過的檔案、diff、留言、還原、commit | 7 |
| `ui-files` | `sidebar.right` | 檔案樹和唯讀的檔案內容 | 7 |
| `ui-terminal` | `panel.bottom` | Agent 那台機器上的終端機 | 7 |
| `ui-tasks` | `sidebar.right` | 目前的計畫、子 session、背景命令（A3） | 8 |

`ui-sessions`：

- 清單照 `cwd` 分組，步驟 7 起照 [`project`](agent.md#agentservice)。組的標題是目錄的名稱和路徑，可以收合；組照裡面最新的 session 排。旁邊的「+」在那個目錄開一個新的 session。
- 每一列有標題、狀態和時間。狀態只顯示最要緊的一個，順序是：等你回答、執行中、上一個 turn 失敗、未讀。
- 清單上面有三個篩選：全部、等你回答、執行中，後面兩個寫著有幾個。
- 清單照最後一個 turn 的時間排。改名和封存不會讓 session 跳到最上面。
- 未讀是視窗自己記的：每個 session 看到的最後一個 `seq` 存在[視窗的狀態](#視窗的設定和狀態)裡。Session 不在畫面上時 turn 結束了，就是未讀。
- 子 session 縮排在父 session 底下，標題前面是 agent 定義的名稱，父 turn 結束後收起來。
- 搜尋比對標題和目錄，快捷鍵是 `secondary-k`。同一個輸入框也找[對話的內容](agent.md#搜尋)：符合的 session 列在上面，符合的訊息列在它們底下，每一筆兩行，上面是訊息的片段，下面是誰說的、多久以前和 session 的標題。點了會打開那個 session，並且捲到那一則訊息。篩選只管 session，不管訊息。
- 右鍵選單有改名、封存、刪除和複製 id，滑過去時那一列右邊的「…」是同一份選單。刪除要再確認一次。
- 封存的 session 不在清單裡。清單最底下有一列說封存了幾個，點了打開設定的 Archived sessions 那一頁。
- 新的 session 的快捷鍵是 `secondary-n`。
- 步驟 7 起，清單底下顯示[現在連的是哪一台機器](remote.md#切換機器)，點了可以切換。

`ui-chat` 的對話：

- 使用者的訊息標上 You，滑過去可以複製。單行且不超過 100 個字的訊息當標題排，跟新 session 和設定頁的標題共用襯線字型。找不到適合的字型時用介面字型加粗。長訊息和多行訊息用一般內文的字級。
- 推理顯示成一列「Thought for 6s」，點開是[摘要](llm-auth.md#推理的強度和顯示)。沒有摘要的只顯示時間。時間從事件的 [`at`](agent.md#session-事件) 算。後面接著唯讀的呼叫時，兩個合成一列：「Thought for 6s · read 5 files · searched twice」。
- 工具和思考按順序排在時間軸上。內建的 tool 各有自己的畫法，其餘的顯示名稱、參數和輸出。
  - `read_file`、`list_dir` 和 `read_output` 是一行。
  - 連續的、沒有副作用的呼叫收成一行摘要，例如「讀了 5 個檔案」，點開才列出每一個，右邊是讀到幾行或找到幾筆。
  - `write_file` 和 `edit_file` 顯示檔名和增減的行數，展開是 diff。Diff 從呼叫的參數算，所以沒有行號。
  - `shell` 顯示命令、執行中輸出的最後幾行、結束的狀態和花的時間。成功的收成一行，失敗的留著最後幾行。
  - `shell_start`、`shell_stop`、`shell_read` 是一般的工具列：顯示命令或 job id、狀態和結果，有一個「Show job」按鈕發出 `UiShell::show_job`，打開 Tasks 面板並標出那個工作。`shell_start` 的核准卡片問「Run this command in the background?」，多一行說明它最多跑多久。
  - `update_plan` 在時間軸上列出每一步和它的狀態。同一個 turn 裡之後的更新改同一列。
  - `run_script` 顯示腳本和結果，裡面的核准請求照樣顯示成卡片。
- 核准卡片照 tool 問不同的問題，例如「Run this command?」和「Edit this file?」，內容是命令或 diff，其他的 tool 顯示整份參數。按鈕是 Allow once、請求裡[每一條可以記住的規則](agent.md#模式和記住的規則)各一顆、Deny。按下記住的那一顆，範圍是這個 session；它旁邊的箭頭可以改選這個目錄。另有一個欄位寫「改成怎麼做」，送出就是附說明的拒絕。Enter 是 Allow once，Esc 是 Deny。巢狀的呼叫標出是哪個 tool 發起的。
- 模型呼叫重試時顯示原因和要等多久，重試成功後這一列消失。
- 串流收到第一段 `phase: final_answer` 的文字時就先收合工作，`commentary` 和後來的思考留在工作裡。重試時取消預先收合。模型沒標記時等 turn 結束才判斷，略過回答後的思考。
- Turn 結束時（完成、取消或失敗都一樣），這一輪的工作收成一列「Worked for 2m 05s」，點一下展開，再點一下收回。思考、讀檔摘要、工具呼叫、子 session、重試、已回答的問題和計畫卡片、中間的助理文字都收在裡面；使用者的訊息和圖片、分隔線、最後一則回答和 turn 結尾的統計列留在外面。沒有工作的 turn 不加這一列。讀入舊對話時已結束的 turn 預設收合，展開狀態不寫進視窗的狀態；搜尋跳到收在裡面的訊息時自動展開那一組。
- 收合的摘要還列出失敗次數，以及成功的命令、讀取和搜尋次數。成功寫入的檔案依路徑去重，點檔案數打開工作區的 Review。
- Turn 結尾的操作列可以複製回覆、fork 和還原，並列出時間、token 和花費。失敗時顯示原因。有變更時，Review 按鈕上的增減行數來自工作區快照，包含透過 shell 改的檔案。
- 模型改了、歷史被壓縮了（步驟 8），各是一條分隔線。
- 子 session 是一張卡片：標題、狀態，以及打開它的按鈕。
- 對話裡的 diff 是自己畫的增減行：呼叫的參數裡沒有行號，也不需要整個檢視器。Review 用 GPUI Kit 的 `diff` 元件。

`ui-chat` 的輸入框：

- Turn 進行中，Stop 和送出的按鈕都在。
- 沒有 turn 在跑時，Enter 送出。Turn 進行中，Enter 是[排隊](agent.md#排隊和插話)，`secondary-enter` 是插話；哪一個是 Enter 可以在設定頁對調。
- 排著的訊息列在輸入框上面。每一則可以移除、拿回輸入框修改，或改成插話。
- Turn 被取消或失敗時，退回的訊息回到輸入框，接在草稿後面。
- 輸入框是空的時，上下鍵叫出這個 session 送過的訊息。
- 打 `/` 在輸入框上面列出 Command，跟 `secondary-shift-p` 是同一份清單，順序也一樣，也帶著使用者自己改過的快捷鍵。每個詞都要在標題或名稱裡，不管大小寫和順序。上下鍵移動，Enter 執行，Esc 收起；執行或收起之後，`/` 和後面的文字一起消失。一個都不符合時不是清單，那一行照原樣是一則訊息。清單一次顯示 8 個，其他的寫在最後一行。
- 輸入框底下有一排：agent 的名稱、模型和推理強度、[模式](agent.md#模式和記住的規則)、context 用了多少、Stop 或 Send。Agent 不是選單：新的 session 一律用 `default`。`ui-chat` 註冊 `New session with the creative agent` 這個 Command，執行時把下一個新 session 的 agent 設成 `creative`（profile 沒有那個定義時回錯誤）；它是一次性的，送出或換到別的 session 之後就回到 `default`。標籤顯示目前 session 的定義，或下一個新 session 的定義。
- 模型選單可以搜尋，照 provider 分組，最近用過的排在最上面。設定頁可以隱藏用不到的模型。不能調強度的模型不顯示強度。
- 推理強度平常只顯示目前的等級。點開後，中央的直排檔由下往上是 Med、High、Max，較低的等級從左邊接入，其他等級從對應的主檔向右分支。只列模型支援的等級。點選或拖曳都能換檔。拖曳時，滑塊會吸附到鄰近的檔位，放開才套用；在排檔區外放開則回到原檔。也能用方向鍵沿著檔槽移動，Home 跳到最上面的主檔，End 跳到最下面的主檔，Enter 確認、Esc 取消。Turn 進行中只能看，不能改。
- 預覽時滑塊沿檔槽滑動，轉彎不抄捷徑，到位時稍微回彈（約 160 ms）。等級生效後，按鈕上的文字隨升降檔向上或向下滾動（約 140 ms）。動畫不阻擋操作；開啟「減少動態效果」時直接顯示結果。
- 選單的內容在打開的那一刻就定了。所以模型的選單要等 agent 說過它有哪些之後才能按，設定頁上的那一個也一樣。
- 新的 session 是一個置中的大輸入框，底下選目錄，選法跟[第一版](#第一版的-ui-插件)一樣。步驟 7 加上機器、分支和「開一個新的 worktree」。Agent 在同一個 process 時，機器只是寫著 This Mac；連到 server 時可以從那裡切到另一台，跟側欄底下的那一個一樣。
- 步驟 7：打 `@` 列出[名稱相符的檔案](workspace.md#workspaceservice)，選了之後在文字裡留下路徑。
- 步驟 8：可以貼上或拖進[圖片](agent.md#圖片)。模型不收圖片時，送出之前就說明。
- 步驟 8：`ask_user` 的[問題](agent.md#問使用者)顯示成卡片，用 GPUI Kit 的 `questionnaire`；計畫提出來時的卡片讓使用者選接下來的模式。

`ui-status`：

- 多了目前這個 session 的狀態，例如「等核准 0:42」，以及這個 session 到目前為止的花費。金額算不出來時不顯示。
- 左邊是連線和 session 的狀態，前面的圓點是綠的、黃的（重連中）或紅的（版本不合）。右邊依序是插件的 StatusItem、用量和 Command 清單的按鈕。用量顯示 session 總金額或 Usage，點開看完整模型名稱、context 和花費。新 session 只有選好模型時才顯示 Model。
- 步驟 7 起，[連線的清單](remote.md#切換機器)也是它管，因為它本來就只依賴 `contracts/remote`。

`ui-review`、`ui-files` 和 `ui-terminal` 的行為跟著它們的 contract，寫在 [workspace.md](workspace.md)。

`ui-tasks`：

- 上半是目前的[計畫](agent.md#計畫)：每一項和它的狀態，跟著模型的更新變。
- 中間是這個 session 開過的子 session：標題、狀態、花的時間，點了打開。分頁上寫著還有幾個在跑。
- A3 起還有[背景命令](agent.md#背景命令)：命令、花的時間、狀態、最後幾行輸出和 Stop 按鈕。Stop 直接呼叫 `ShellJobs::stop`，不需要模型同意；按下後按鈕消失，狀態和輸出跟著訂閱更新。工作結束只改這一列，不自動開下一輪模型呼叫。這個區塊只在有工作時出現；server 沒有匯出 `tools.jobs` 或舊的 server 不認識它時整個不出現。`UiShell::show_job` 打開這個面板並標出指定的工作。
- 分頁上的數字是還在跑的子 session。

## GUI 框架：gpui

GUI 用 gpui，從 crates.io 上的 0.3.0 開始。

- gpui 0.3.0 的平台後端在另一個 crate `gpui_platform`，app 從 `gpui_platform::application()` 建立。它跟 gpui 釘在同一個版號，只有 `ui-native-api` 依賴它。Feature 照 gpui 自己的範例開 `wayland`、`x11`、`font-kit`。
- `ui-native-api` 把 View 工廠定義成「在 UI 執行緒上建立一個型別抹除過的 gpui view」。確切的簽名以 gpui 0.3 的 API 為準。
- 0.3.0 的 `open_window` 是非同步的，回傳一個 `Task`。`ui-shell` 的 `apply` 等視窗開好才回傳。
- 每個 UI 插件持有自己的 entity 和狀態。Shell 只持有各 slot 裡的 view，不知道插件內部的型別。
- gpui 有自己的 executor，不是 tokio。mh runtime 跑在自己的 tokio 執行緒上；UI 插件用 channel 收 `AgentService` 的事件，再回到 gpui 的主執行緒更新 entity。tokio 的 channel 可以直接在 gpui 的 executor 上等，不需要 tokio 的 runtime，也不用輪詢。
- 串流對話裡的每一則訊息是一個獨立的 entity，新的 token 只讓那一則訊息重畫。
- gpui 還在 1.0 之前，每一版都可能有 breaking change。版本釘在確切的版號，升級當成一次獨立的修改。
- 元件庫用 GPUI Kit，crate 的名稱是 `gpui-component`。Dock、virtual list、markdown 和 diff 都用它的元件，不自己寫。它用 `=` 指定 gpui 的版本，所以兩個要一起升級。

下面三件事都確認過了。第一件是開工前的實驗，見[結果](milestones.md#gpui-加-tokio-的結果)；另外兩件見[步驟 4 的結果](milestones.md#4-gui)。

- 主執行緒跑 gpui、背景跑 tokio 的組合能正常啟動和結束；`ui-shell` 停用再啟用後，視窗能重新打開。
- 三個 slot 的 shell 能在執行期加入和移除 view。
- 對話有 5,000 則訊息時，捲動和串流的 frame time 第 95 百分位不超過 16 毫秒。這個門檻是建議值。

## 測試

`ui-native-api` 的 `test-support` feature 提供 `Screen`：一個沒有顯示伺服器的 gpui app，跑在測試的執行緒上。測試從無障礙樹讀畫面上的文字，用按鍵和按鈕的位置操作。所以每個有意義的元素都要有無障礙標籤，沒有標籤的東西測試看不到，螢幕報讀器也看不到。停用的按鈕不能點，測試跟使用者一樣要等它可以按。

- `crates/mh-cli/tests/gui.rs` 用整個 profile 的插件測完成條件。
- 無障礙樹看不出排版和顏色。`cargo run -p mh-cli --example screens -- <目錄> [dark]` 把真的視窗畫成圖片，模型照劇本回答，內容跟 [mockup](mockups/README.md) 一樣，讓人拿來對照。改了外觀之後跑一次。
- 顯示伺服器連不上的情況要用真的 `mh`，只在 Linux 上測，在 `crates/mh-cli/tests/command.rs`。

## 之後才做

- TUI 和 Web 前端。
- 讓插件宣告自己的 slot，例如檔案樹的右鍵選單。
- [手機遙控](remote-control.md#三個畫面)是 `js/mobile-web/` 的獨立手機網頁，由 `remote-web` 同源提供。Inbox 分組列出等待、執行、失敗與完成的任務；進入對話才能核准一次、拒絕、回答或停止該輪。新任務先選電腦的目錄，再選 Agent、模型與 Ask／Plan。斷線停用寫入，重連補歷史，未確認的請求由使用者決定是否重試。
- 主流有、但[決定先不做](decisions.md#2026-12-30-重新設計-gui-之後)的：內建瀏覽器、分割檢視和多視窗、語音輸入、PR 和 CI 的畫面。
- 釘選 session、把好幾台機器的 session 列在同一個清單、分 session 的 StatusItem。
