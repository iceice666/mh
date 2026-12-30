# UI

GUI 也是插件：`ui-shell` 開視窗並管理 slot，其他 UI 插件把自己的貢獻放進 slot。Agent 端的插件碰不到 `ui-shell`，它們的 Command 和 StatusItem 透過 `UiRegistry` 送過來。UI contract 不含任何 GUI 框架的型別，gpui 的型別只出現在 `ui-native-api` 和名稱以 ui- 開頭的插件裡。

## Slot

```text
window
├── titlebar
├── sidebar.left
├── workspace.tabs
├── sidebar.right
├── panel.bottom
└── statusbar
```

Slot 是一個 enum，第一版只有上面六個，插件不能宣告新的 slot。

```rust
/// 在 contracts/ui。給 client 端的插件加 Command 和 StatusItem。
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

- Slot 只給 View 用。Command 和 StatusItem 不指定 slot：StatusItem 一律放在 `statusbar`，Command 由 `ui-shell` 列出並綁上快捷鍵。從 `UiFeed` 來的項目也一樣。
- View 工廠不是 `Callback`：它要在 UI 執行緒上同步執行，參數是 gpui 的型別。它的收尾由 `ViewHost` 登記的撤銷負責，見[執行緒](#執行緒)。
- Action 透過 `on_action` 送回插件。結果由 `ui-shell` 顯示：成功的文字和錯誤都是短暫出現的通知。每個 Action 在自己的 task 裡跑，所以一個很久的登入不會擋住別的 Command。
- 使用者正在看哪一個 session 由 `ui-shell` 記住。`ui-sessions` 改它，`ui-chat` 和 `ui-status` 跟著它，這三個插件互相不認識。
- 快捷鍵寫成 `secondary-shift-l` 這種形式，`secondary` 在 macOS 是 Command，其他平台是 Ctrl。`ui-shell` 自己用掉兩個：`secondary-shift-p` 打開 Command 清單，`secondary-q` 結束程式。
- 兩個 Command 用同一個快捷鍵時，插件名稱的字典序排前面的生效，另一個記一筆警告。這樣結果不看啟動順序。Client 本機的 Command 一律優先於從 `UiFeed` 來的。

## 三種貢獻

| 種類 | 內容 | 誰能提供 | 從哪裡註冊 |
| --- | --- | --- | --- |
| View | 一塊原生畫面 | In-tree 的 Rust 插件 | `ViewHost` |
| Command | Id、標題、快捷鍵，觸發一個 Action | Rust 和 JS 插件 | Client 端用 `UiShell`，agent 端用 `UiRegistry` |
| StatusItem | 一段文字，可以附帶一個 Action | Rust 和 JS 插件 | 同上 |

Action 是可序列化的 id 加 JSON payload，再加上觸發時使用者正在看的 session id（可能沒有）。UI 把 Action 送回註冊它的插件。Command 和 StatusItem 是純資料，所以 JS 插件在沒有描述式 UI 的情況下也能加按鈕和狀態。

## Agent 端插件的貢獻

Agent 端的插件，包括所有 JS 插件，可能跑在沒有視窗的 server 上。它們用 `UiRegistry` 註冊 Command 和 StatusItem，client 用 `UiFeed` 拿到內容並顯示。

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
  - Browse 打開目錄瀏覽，點名稱進去，Up 回上一層，「Use this directory」選定正在看的這一個。也可以直接打路徑，打到一半時列出開頭相符的。隱藏的目錄要打了 `.` 才列出來。
  - Recent 列出最近的 session 用過的 10 個目錄（建議值）。
  - 空白就用 agent 的預設值，它顯示在空的欄位裡。Agent 沒有預設值時，欄位先填上一個 session 的目錄；一個 session 都沒有時直接打開目錄瀏覽，從家目錄開始。
  - 目錄不能用時，打好的訊息還在，改掉目錄再送一次就好。
- 已經開始的 session 顯示它的工作目錄，不能改。
- 核准請求顯示整份參數，按鈕是 Approve 和 Reject。
- 回覆用 markdown 顯示。mh 沒有給 gpui HTTP client，所以回覆裡的遠端圖片不會被下載。這是故意的：模型可以把對話的內容放進圖片的網址。

第一版只用到 `workspace.tabs`、`sidebar.left`、`statusbar` 三個 slot。其餘三個有定義，但沒有插件往裡面放東西。終端機和檔案樹的插件不在第一版，本機和遠端都一樣。

串流對話、markdown、diff 和終端機一律是原生元件。之後即使有描述式 UI，這四樣也不改。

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

`ui-native-api` 的 `test-support` feature 提供 `Screen`：一個沒有顯示伺服器的 gpui app，跑在測試的執行緒上。測試從無障礙樹讀畫面上的文字，用按鍵和按鈕的位置操作。所以每個有意義的元素都要有無障礙標籤，沒有標籤的東西測試看不到，螢幕報讀器也看不到。

- `crates/mh-cli/tests/gui.rs` 用整個 profile 的插件測完成條件。
- 顯示伺服器連不上的情況要用真的 `mh`，只在 Linux 上測，在 `crates/mh-cli/tests/command.rs`。

## 之後才做

- 描述式 UI：一份固定的元件 catalog，JS 插件只能用 catalog 裡的元件組畫面。
- TUI 和 Web 前端。
- 讓插件宣告自己的 slot，例如檔案樹的右鍵選單。
