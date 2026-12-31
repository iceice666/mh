# Runtime 核心

核心實作 Cordis 模型的一個小子集：每個插件實例擁有一個 scope，透過 `ctx` 做的每件事都記在這個 scope 上，卸載時反向撤銷。核心 crate 不依賴任何 contract crate。

## Plugin 介面

```rust
#[async_trait]
pub trait Plugin: Send + Sync + std::any::Any {
    fn manifest(&self) -> Manifest;
    async fn apply(&self, ctx: Context) -> anyhow::Result<()>;
}

pub struct Manifest {
    pub name: &'static str,
    pub requires: Vec<ServiceKey>, // 全部到齊才會呼叫 apply
    pub provides: Vec<ServiceKey>,
}

/// 由 contract 的 trait 型別決定：TypeId，加上給人看的型別名稱。
pub struct ServiceKey { /* ... */ }

impl ServiceKey {
    pub fn of<T: ?Sized + 'static>() -> Self; // ServiceKey::of::<dyn AgentService>()
}
```

插件的設定由它的建構函式接收，`Plugin` 和 `Context` 都沒有設定的介面，核心也不認識 TOML。`manifest` 可以依設定而不同，例如 `rpc-server` 的 `requires` 跟著 `export` 走；同一個實例每次回傳的內容要相同。

`ServiceKey` 不需要 contract crate 替它實作任何東西，所以不依賴 `mh-core` 的 contract 也能當成 Service，例如 `contracts/auth`。設定檔、JS 和 RPC 用的字串名稱是另一張表，見 [Service 的名稱](contracts.md#service-的名稱)。

Manifest 由 runtime 檢查：

- `provide` 或 `require` 一個沒宣告的 key，回傳錯誤。
- `apply` 成功回傳時少了 `provides` 宣告的 Service，這次 `apply` 當成失敗。
- 兩個已加入的插件宣告同一個 `provides`，`start` 直接報錯並指出是哪兩個。所以執行期不會出現第二個提供者。

錯誤型別分兩種：

- 插件自己的程式回傳 `anyhow::Result`，也就是 `apply` 和事件 handler。核心只需要把錯誤記成文字。
- 核心的方法回傳 `mh_core::Result`，包括 `Context` 和 `Runtime` 的方法。它的錯誤是 `mh_core::Error` 這個 enum，呼叫者可以依種類處理。在 `apply` 和 handler 裡可以直接用 `?` 往外傳。

## Runtime 介面

`Runtime` 給 host 用，也就是 `mh-cli` 和測試。插件拿不到它，`ctx` 上也沒有對應的方法。簽名是草案。

```rust
impl Runtime {
    pub fn new() -> Self;
    /// 跟 `new` 一樣，但是時限由呼叫者決定。
    pub fn with_limits(limits: Limits) -> Self;
    /// 只能在 `start` 之前呼叫。
    pub fn add(&self, plugin: Arc<dyn Plugin>) -> Result<()>;

    /// 檢查 manifest（循環、重複的提供者），再啟動全部插件。
    pub async fn start(&self) -> Result<()>;
    /// 檢查完整的候選插件集合，包括是否缺少必要的服務。
    pub fn validate_plugins(plugins: &[Arc<dyn Plugin>]) -> Result<()>;
    pub async fn reconfigure(&self, plugins: Vec<Arc<dyn Plugin>>) -> Result<()>;

    /// dispose 一個插件，並讓它停在 Disabled。
    pub async fn disable(&self, name: &str) -> Result<()>;
    /// 重新啟用 Disabled 或 Failed 的插件。Unclean 的插件回傳錯誤。
    pub async fn enable(&self, name: &str) -> Result<()>;

    pub fn status(&self) -> Vec<PluginStatus>;
    /// 照依賴的反向 dispose 全部插件。
    pub async fn shutdown(&self);
}

pub struct PluginStatus {
    pub name: String,
    pub state: PluginState,
    pub waiting_for: Vec<ServiceKey>, // Pending 時還缺哪些 Service
    pub error: Option<String>,        // Failed 的原因
}

/// 預設是 decisions.md 的建議值。
pub struct Limits {
    pub dispose_timeout: Duration,      // 一個 scope 的 dispose
    pub effect_timeout: Duration,       // 超時後每個 effect
    pub task_grace: Duration,           // task 的寬限時間
    pub notification_timeout: Duration, // 通知事件 handler 的預設時限
}
```

- `reconfigure` 接收完整的插件集合。host 先確認相關工作已結束，未修改的實例沿用原本的
  `Arc`。核心與手動開關插件的操作互斥，先停用被替換或移除的插件和消費者，等啟停任務
  結束後再更換清單並更新服務索引。手動停用狀態依名稱保留。若新插件啟動失敗，嘗試回復
  原本的插件集合。已經清理逾時的插件需要重啟。設定差異與視窗、RPC 的重啟界線由 host 判斷。
- `start`、`enable`、`disable` 都等 runtime 靜止才回傳，也就是沒有插件在 Applying 或 Disposing。測試和 `mh-cli` 不用另外輪詢。
- `start` 和 `enable` 不回報 `apply` 的失敗。有插件落到 Failed，或停在 Pending 等一個沒人提供的 Service，它們仍然回傳 `Ok`，host 要自己看 `status`。`start` 的錯誤只有 manifest 的問題：重複的提供者和循環。
- `disable` 的插件沒有乾淨結束時回傳錯誤，插件停在 Unclean，不是 Disabled。對已經 Unclean 的插件呼叫 `disable` 也回傳錯誤。
- 狀態的轉換由 runtime 自己的 task 執行。呼叫 `enable` 或 `disable` 的 future 中途被丟掉時，已經開始的轉換照樣做完。
- 條件滿足的插件並行 `apply`。Handler 的順序不看啟動順序，見[事件](#事件)。
- 四個時限用 `Runtime::with_limits` 設定，`Runtime::new` 用[建議值](decisions.md#建議值)。測試用它把時限縮短。
- `Runtime` 沒有取得 Service 的方法。Host 要用 Service 時，自己也寫成插件加進來；`mh-cli` 的命令列前端就是這樣做的，見[命令列](profiles.md#命令列)。
- 執行期停用和啟用插件的入口是 `host-admin` 插件，見 [Rust 插件](plugins.md#rust-插件)。它的建構函式從 `mh-cli` 拿到 `Runtime` 的 handle。它是 host 自己的一部分，其他插件仍然拿不到 `Runtime`。

### Panic

Runtime 不會因為插件 panic 而結束。

| 發生的地方 | 處理 |
| --- | --- |
| `apply` | 當成回傳錯誤，插件進入 Failed |
| 事件 handler | 當成 handler 出錯 |
| `spawn` 的 task | 記 log，插件的狀態不變 |
| Callback | 記 log，呼叫者得到 `Gone` |
| Effect 的撤銷動作 | 記 log，繼續執行後面的 effect |

## Primitive

| Primitive | 簽名（草案） | 作用 |
| --- | --- | --- |
| provide | `ctx.provide::<dyn T>(Arc<dyn T>)` | 註冊一個 Service；`apply` 成功回傳後才對外可見；scope 結束時自動撤回 |
| require | `ctx.require::<dyn T>() -> Result<Arc<dyn T>>` | 取得 manifest 宣告過的 Service；沒宣告就回傳錯誤 |
| effect | `ctx.effect(undo)` | 登記一個撤銷動作；`undo` 是一個 future，不是 closure；scope 結束時反向執行 |
| spawn | `ctx.spawn(future)` | 啟動屬於這個 scope 的 task；scope 結束時取消，見 [Task 的取消](#task-的取消) |
| on | `ctx.on::<E>(handler)`、`ctx.on_with::<E>(opts, handler)` | 監聽事件；handler 是 async；`apply` 成功回傳後才開始收事件；scope 結束時自動取消訂閱 |
| emit | `ctx.emit(event).await` | 發送事件，並等所有 handler 跑完；回傳型別由事件的模式決定 |
| child | `ctx.child(name) -> Result<Context>` | 開一個可以單獨 dispose 的子 scope；名稱重複時回傳錯誤；父 scope 結束時一併結束，見[子 scope](#子-scope) |
| callback | `ctx.callback(f) -> Callback<A, R>` | 把一個 async closure 綁在這個 scope 上，交給別的插件呼叫；scope 結束時取消執行中的呼叫，見 [Callback](#callback) |

`Context` 可以 clone，`apply` 回傳後仍然能用，例如在 task 裡 `emit`。Scope 結束後，回傳 `Result` 的方法都回傳錯誤。`emit` 的回傳型別由事件的模式決定，沒有地方放這個錯誤：通知事件直接不送；攔截事件回傳 `Rejected`，原因是 `Disposed`，`by` 是發送者自己的 scope。

`js-host` 用 `child` 替每個 JS 插件開一個能單獨 dispose 的 scope。載入另一個完整插件實例的 `mount` 延到有需要時再加。

### Callback

插件把自己的程式交給別的插件呼叫時，一律包成 `Callback`：tool 的 `run`、Command 的 `on_action`、協定插件的實作。Contract 裡這類欄位的型別就是 `Callback`，所以不會漏掉。唯一的例外是 View 工廠：它要在 UI 執行緒上同步執行，收尾由 `ViewHost` 負責，見[執行緒](ui.md#執行緒)。

```rust
impl<A, R> Callback<A, R> {
    /// Scope 已經結束、在呼叫途中結束，或 callback panic 時，回傳 `Err(Gone)`。
    pub async fn call(&self, args: A) -> Result<R, Gone>;
}
```

- 執行中的呼叫在 scope dispose 時被取消，跟事件 handler 一樣。呼叫者的 task 不會留在一個已經卸載的插件裡。
- `Callback` 可以 clone，也可以放在別的插件的資料結構裡。它不會讓 scope 活得更久；scope 結束後，呼叫它只會得到 `Gone`。
- 跟 handler 不同，callback 交出去之後立刻能被呼叫，不等 `apply` 回傳。要等初始化完成才能用的東西，放在 `apply` 的最後才註冊。

## 生命週期

1. **Pending**：等 `requires` 裡的 Service 全部出現。撤回中的 Service 不算。
2. **Applying**：`apply` 執行中。這段期間 `provide` 的 Service 和 `on` 的 handler 都先暫存：別的插件看不到 Service，handler 也收不到事件。
3. **Active**：`apply` 成功回傳，暫存的 Service 和 handler 一次生效。
4. **Disposing**：照 [Dispose 的順序](#dispose-的順序)結束。因為上游撤回而 dispose 的插件回到 Pending。
5. **Failed**：`apply` 回傳錯誤或 panic。已登記的 effect 反向執行，暫存的 Service 和 handler 丟棄，不自動重試。
6. **Disabled**：由 `Runtime::disable` 停用。Service 回來也不會自動啟動，要呼叫 `Runtime::enable`。
7. **Unclean**：dispose 有步驟被放棄，沒有乾淨結束。

邊界情況：

- 啟動時先檢查 `requires` 有沒有循環。有就直接報錯並列出循環裡的插件，不讓它們停在 Pending。
- `apply` 進行中上游 Service 被撤回時，runtime 取消這次 `apply`，照 Failed 的方式撤銷，再讓插件回到 Pending。
- Dispose 時還在執行的 handler 和 callback 直接取消，不等它跑完。攔截事件的 handler 被取消時視為拒絕，原因是 `Disposed`。

### Dispose 的順序

1. 把自己 provide 的 Service 標成撤回中。依賴解析當它已經不在，所以回到 Pending 的消費者不會因為它而啟動；已經拿到 `Arc` 的消費者還能呼叫。
2. 等所有消費者 dispose 完。這個順序是遞迴的。
3. 停止接收新事件，觸發 cancellation token，取消執行中的 handler 和 callback。
4. Dispose 所有子 scope，順序跟建立時相反。
5. 等 task 結束，見 [Task 的取消](#task-的取消)。
6. 反向執行 effect。
7. 釋放 Service。

第 3、5、6 步合起來的時限建議 5 秒，每個 scope 各自計算。等消費者和子 scope 結束的時間不算在內。

時限到的時候：

- Runtime 放棄正在等的那一步。還沒結束的 task 留給 abort，卡住的 effect 直接丟掉。
- 還沒執行的 effect 仍然依序執行，每個最多等 1 秒（建議值）。Registry 裡的登記靠 effect 移除，不能因為前面一個卡住就全部留下。
- 第 7 步一定執行。Service 釋放後，消費者停在 Pending，不會對著一個沒收乾淨的提供者重新啟動。
- 有任何一步被放棄，插件就標成 Unclean。Runtime 記 log，繼續 dispose 其他插件。Process 重啟前不再啟用它，避免兩份實例搶同一個 port 或資料庫。
- 子 scope 有步驟被放棄時，父插件 dispose 完之後也標成 Unclean。單獨 dispose 一個子 scope 而超時，`child.dispose()` 回傳錯誤，父插件維持 Active，同名的子 scope 不能再開。

### Task 的取消

每個 scope 有一個 cancellation token，用 `ctx.cancel_token()` 取得。取消分成兩段：

1. 觸發 token，等 task 自己結束。寬限時間建議 1 秒，算在 dispose 的時限裡。
2. 還沒結束的 task 直接 abort。Abort 只會在 `.await` 的地方生效。

`ctx.stop_token()` 更早觸發：runtime 一決定要停這個插件就觸發，這時依賴它的插件都還沒 dispose。插件用它分辨「我要停了」和「我用到的東西壞了」。例如使用者在等核准時按 Ctrl-C，`approval-default` 會比 `agent-default` 先停；turn 的 token 掛在 `stop_token` 底下，所以記成取消，不是失敗。

需要收尾的 task 要監聽 token，例如 agent loop 在這段時間寫入 `TurnEnded`。會長時間佔住執行緒的工作也要自己檢查 token。

### 子 scope

子 scope 的 `Context` 多兩個方法。在插件自己的 scope 上呼叫會回傳錯誤，因為那個 scope 由 runtime 管理。

| 方法 | 作用 |
| --- | --- |
| `child.activate() -> Result<()>` | 讓暫存的 handler 生效 |
| `child.dispose().await -> Result<()>` | 單獨 dispose 這個子 scope，步驟和時限跟插件的 dispose 相同；不影響父 scope 和其他子 scope |

- 子 scope 一開始也是暫存狀態：`activate` 之前，`on` 登記的 handler 不生效。父 scope 還沒 Active 時，要等父 scope 也 Active 才生效。
- 子 scope 不能 `provide`，呼叫會回傳錯誤。它能 `require` 的範圍跟父插件的 manifest 相同。
- 同一個父 scope 底下，還活著的子 scope 名稱不能重複。
- `js-host` 在 JS 插件的 `apply` 成功後呼叫 `activate`；`apply` 失敗就呼叫 `dispose`。
- 子 scope 的 dispose 不能卡在 JS 執行緒上。[實驗](milestones.md#quickjs-的上限的結果)顯示一條卡在內建函式裡的執行緒可能幾十秒後才結束，照著等就會超時，同名的子 scope 不能再開，插件也就不能重新載入。所以 `js-host` 的 effect 只等很短的時間就放手，而那條執行緒上不放任何屬於 scope 的東西，見[上限怎麼把關](plugins.md#上限怎麼把關)。

## Service 撤回

- 提供者要卸載時，照 [Dispose 的順序](#dispose-的順序)：先把 Service 標成撤回中，等所有 require 它的插件 dispose 完，自己才結束。
- Service 再次出現後，Pending 中的消費者自動重新 `apply`。
- `require` 拿到的 `Arc` 只能放在 scope 擁有的東西裡：`apply` 的區域變數、`spawn` 的 task、事件 handler、callback 和 effect 的 closure、自己 `provide` 的物件。
- Debug build 檢查洩漏：提供者 dispose 完、runtime 也放掉自己持有的 `Arc` 之後，用 `Weak` 看 strong count。大於 0 就記一筆警告，列出當時的消費者。不能在提供者還持有物件時檢查，因為同一個物件可以提供多個 contract，strong count 本來就大於 1。Unclean 的插件不檢查。
- 一個 contract 同時只能有一個提供者，由 `start` 檢查 manifest 保證。需要多個實作並存的東西（例如 tool）透過 [registry](contracts.md#registry) 註冊。

## 事件

事件型別用 `Mode` 宣告自己的模式。Handler 收到什麼、回傳什麼，以及 `emit` 的回傳型別，都由模式決定。

```rust
pub trait Event: Send + Sized + 'static {
    const NAME: &'static str;
    type Mode: EventMode<Self>; // Notification 或 Interception
}

pub trait EventMode<E> {
    type Input: Send;         // handler 收到的值
    type HandlerOutput: Send; // handler 成功時回傳的值
    type Output;              // emit 的回傳值
}

impl Event for ToolBefore {
    const NAME: &'static str = "tool.before";
    type Mode = Interception;
}
```

| 模式 | handler 的執行方式 | `Input` | `HandlerOutput` | `Output` | 用途 |
| --- | --- | --- | --- | --- | --- |
| 通知 `Notification` | 依順序全部呼叫；handler 的錯誤和逾時只記 log | `Arc<E>`，所以 `E` 要是 `Sync` | `()` | `()` | 狀態變化、UI 更新 |
| 攔截 `Interception` | 依順序逐一呼叫；每個 handler 可以改寫事件或拒絕；handler 出錯或逾時視為拒絕 | `E` | `Intercept<E>` | `Result<E, Rejected>` | Tool 執行前的檢查、改寫 context |

Handler 回傳 `anyhow::Result<HandlerOutput>`。它可以是 `async fn`，也可以是 closure。Closure 要自己標參數的型別，因為編譯器在這裡推不出來：通知事件寫 `|event: Arc<E>|`，攔截事件寫 `|event: E|`。這樣 `ctx.on::<E>(handler)` 才能只帶一個型別參數。

`emit` 是 async，會等 handler 跑完。Handler 裡可以 `await`，例如等使用者核准，或等 JS 插件回覆。

Handler 的時限依模式而不同：

- 攔截事件預設沒有時限，因為等使用者核准可能要很久。
- 通知事件預設 5 秒（建議值）。`emit` 會依序等每個 handler，沒有時限的話一個卡住的 handler 就卡住發送者。逾時只記 log，`emit` 繼續呼叫下一個。
- 兩種都能用 `on_with` 的 `timeout` 覆寫。`js-host` 替 JS handler 設這個欄位：攔截事件用它自己的等待時限，通知事件不設，用模式的預設。

`emit` 進行中 handler 有變動時：

- `emit` 開始時就決定這次要呼叫哪些 handler。之後才生效的 handler 不會被這次 `emit` 呼叫。
- 輪到某個 handler 時它的 scope 已經結束，就跳過它。執行到一半 scope 才結束，照取消處理。
- Handler 裡可以再 `emit`，包括同一種事件。

Handler 的順序由三層決定，所以跟插件的啟動順序無關：

1. 優先權。數字小的先執行，預設是 0。
2. 插件名稱的字典序。子 scope 用完整路徑，例如 `js-host/word-count`，所以 JS 插件之間的順序跟載入順序無關。
3. 同一個插件內的註冊順序。

```rust
ctx.on::<ToolBefore>(handler); // 優先權 0，時限用模式的預設
ctx.on::<ToolBefore>(|event: ToolBefore| async move { Ok(Intercept::Continue(event)) });

let opts = HandlerOpts { priority: -10, ..Default::default() };
ctx.on_with::<ToolBefore>(opts, handler); // 比預設早執行

#[derive(Default)]
pub struct HandlerOpts {
    pub priority: i32,
    pub timeout: Option<Duration>, // None 表示用模式的預設
}

/// 攔截事件的 handler 回傳這兩種之一。
pub enum Intercept<E> {
    Continue(E),    // 交給下一個 handler，可以先改寫事件
    Reject(String), // 拒絕並附上理由，後面的 handler 不再執行
}

/// `emit` 一個攔截事件被拒絕時得到的值。
pub struct Rejected {
    pub by: String, // handler 所在的 scope，例如 `js-host/word-count`；發送者的 scope 已經結束時是發送者
    pub cause: RejectCause,
}

pub enum RejectCause {
    Handler(String), // handler 回傳 Reject
    Error(String),   // handler 回傳錯誤或 panic
    Timeout,
    Disposed,        // handler 的 scope 在執行途中結束，或發送者的 scope 已經結束
}
```

發送者要分辨這四種原因。`Handler` 是有人決定拒絕；另外三種是出了問題，不能當成有人拒絕來處理。Agent loop 的做法見[預設的 agent loop](agent.md#預設的-agent-loop)。

沒有「接受並跳過後面 handler」這種結果。一個 handler 要讓後面的 handler 不介入，就在事件上留下記號，由後面的 handler 自己判斷。這樣稽核、改寫參數這類 handler 不會被別的插件跳過。

## 寫插件時的三條規則

- 自己建立的資源（port、檔案、執行緒），建立後的下一行就登記 effect，兩者之間不能有 `.await`。向 registry 註冊不用，registry 會替你登記。
- Dispose 是明確的 async 階段，不依賴 `Drop`。
- 長時間的工作一律用 `ctx.spawn`，不用 `tokio::spawn`。自己開的 OS 執行緒不會被 abort，要登記一個 effect 通知它並等它結束。可能等不到的執行緒是例外，目前只有 `js-host` 和 `ptc-quickjs` 的 JS 執行緒：effect 等一小段時間就放手，條件是那條執行緒上沒有任何屬於 scope 的資源。
