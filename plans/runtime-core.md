# Runtime 核心

核心實作 Cordis 模型的一個小子集：每個插件實例擁有一個 scope，透過 `ctx` 做的每件事都記在這個 scope 上，卸載時反向撤銷。核心 crate 不依賴任何 contract crate。

## Plugin 介面

```rust
#[async_trait]
pub trait Plugin: Send + Sync + 'static {
    fn manifest(&self) -> Manifest;
    async fn apply(&self, ctx: Context) -> Result<()>;
}

pub struct Manifest {
    pub name: &'static str,
    pub requires: Vec<ServiceKey>, // 全部到齊才會呼叫 apply
    pub provides: Vec<ServiceKey>,
}
```

插件的設定由它的建構函式接收，`Plugin` 和 `Context` 都沒有設定的介面，核心也不認識 TOML。`manifest` 可以依設定而不同，例如 `rpc-server` 的 `requires` 跟著 `export` 走；同一個實例每次回傳的內容要相同。

## Runtime 介面

`Runtime` 給 host 用，也就是 `mh-cli` 和測試。插件拿不到它，`ctx` 上也沒有對應的方法。簽名是草案。

```rust
impl Runtime {
    pub fn new() -> Self;
    pub fn add(&self, plugin: Arc<dyn Plugin>) -> Result<()>;

    /// 檢查 `requires` 的循環，再啟動全部插件。沒有插件停在 Applying 時回傳。
    pub async fn start(&self) -> Result<()>;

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
```

## Primitive

| Primitive | 簽名（草案） | 作用 |
| --- | --- | --- |
| provide | `ctx.provide::<dyn T>(Arc<dyn T>)` | 註冊一個 Service；`apply` 成功回傳後才對外可見；scope 結束時自動撤回 |
| require | `ctx.require::<dyn T>() -> Result<Arc<dyn T>>` | 取得 manifest 宣告過的 Service；沒宣告就回傳錯誤 |
| effect | `ctx.effect(undo)` | 登記一個撤銷動作；scope 結束時反向執行 |
| spawn | `ctx.spawn(future)` | 啟動屬於這個 scope 的 task；scope 結束時取消，見 [Task 的取消](#task-的取消) |
| on | `ctx.on::<E>(handler)`、`ctx.on_with::<E>(opts, handler)` | 監聽事件；handler 是 async；`apply` 成功回傳後才開始收事件；scope 結束時自動取消訂閱 |
| emit | `ctx.emit(event).await` | 發送事件，並等所有 handler 跑完；回傳型別由事件的模式決定 |
| child | `ctx.child(name) -> Context` | 開一個可以單獨 dispose 的子 scope；父 scope 結束時一併結束，見[子 scope](#子-scope) |

`js-host` 用 `child` 替每個 JS 插件開一個能單獨 dispose 的 scope。載入另一個完整插件實例的 `mount` 延到有需要時再加。

## 生命週期

1. **Pending**：等 `requires` 裡的 Service 全部出現。
2. **Applying**：`apply` 執行中。這段期間 `provide` 的 Service 和 `on` 的 handler 都先暫存：別的插件看不到 Service，handler 也收不到事件。
3. **Active**：`apply` 成功回傳，暫存的 Service 和 handler 一次生效。
4. **Disposing**：先停止接收新事件，並取消 task 和執行中的 handler；再反向執行 effect；最後撤回 provide。時限建議 5 秒，每個 scope 各自計算，不含等消費者或子 scope 結束的時間。因為上游撤回而 dispose 的插件回到 Pending。
5. **Failed**：`apply` 回傳錯誤。已登記的 effect 反向執行，暫存的 Service 和 handler 丟棄，不自動重試。
6. **Disabled**：由 `Runtime::disable` 停用。Service 回來也不會自動啟動，要呼叫 `Runtime::enable`。
7. **Unclean**：dispose 超時，沒有乾淨結束。

邊界情況：

- 啟動時先檢查 `requires` 有沒有循環。有就直接報錯並列出循環裡的插件，不讓它們停在 Pending。
- `apply` 進行中上游 Service 被撤回時，runtime 取消這次 `apply`，照 Failed 的方式撤銷，再讓插件回到 Pending。
- Dispose 超時時，runtime 記 log，並把這個插件標成 Unclean，然後繼續 dispose 其他插件。Process 重啟前不再啟用它，避免兩份實例搶同一個 port 或資料庫。
- Dispose 時還在執行的 handler 直接取消，不等它跑完。攔截事件的 handler 被取消時視為拒絕。

### Task 的取消

每個 scope 有一個 cancellation token，用 `ctx.cancel_token()` 取得。取消分成兩段：

1. 觸發 token，等 task 自己結束。寬限時間建議 1 秒，算在 dispose 的時限裡。
2. 還沒結束的 task 直接 abort。Abort 只會在 `.await` 的地方生效。

需要收尾的 task 要監聽 token，例如 agent loop 在這段時間寫入 `TurnEnded`。會長時間佔住執行緒的工作也要自己檢查 token。

### 子 scope

子 scope 的 `Context` 多兩個方法。在插件自己的 scope 上呼叫會回傳錯誤，因為那個 scope 由 runtime 管理。

| 方法 | 作用 |
| --- | --- |
| `child.activate() -> Result<()>` | 讓暫存的東西生效 |
| `child.dispose().await -> Result<()>` | 單獨 dispose 這個子 scope，步驟和時限跟插件的 dispose 相同；不影響父 scope 和其他子 scope |

- 子 scope 一開始也是暫存狀態：`activate` 之前，`provide` 和 `on` 登記的東西都不生效。父 scope 還沒 Active 時，要等父 scope 也 Active 才生效。
- `js-host` 在 JS 插件的 `apply` 成功後呼叫 `activate`；`apply` 失敗就呼叫 `dispose`。

## Service 撤回

- 提供者要卸載時，runtime 先 dispose 所有 require 它的插件，再 dispose 提供者。這個順序是遞迴的。
- Service 再次出現後，Pending 中的消費者自動重新 `apply`。
- `require` 拿到的 `Arc` 只能放在 scope 擁有的東西裡：`apply` 的區域變數、`spawn` 的 task、事件 handler 和 effect 的 closure、自己 `provide` 的物件。
- Debug build 檢查洩漏：提供者 dispose 完、runtime 也放掉自己持有的 `Arc` 之後，用 `Weak` 看 strong count。大於 0 就記一筆警告，列出當時的消費者。不能在提供者還持有物件時檢查，因為同一個物件可以提供多個 contract，strong count 本來就大於 1。
- 一個 contract 同時只能有一個提供者，第二個 `provide` 回傳錯誤。需要多個實作並存的東西（例如 tool）透過 registry Service 註冊。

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

Handler 回傳 `Result<HandlerOutput>`。

`emit` 是 async，會等 handler 跑完。Handler 裡可以 `await`，例如等使用者核准，或等 JS 插件回覆。

Handler 預設沒有時限，因為等使用者核准可能要很久。需要時限的 handler 用 `on_with` 的 `timeout` 指定。JS handler 的時限由 `js-host` 自己管，不用這個欄位。

Handler 的順序由三層決定，所以跟插件的啟動順序無關：

1. 優先權。數字小的先執行，預設是 0。
2. 插件名稱的字典序。子 scope 用完整路徑，例如 `js-host/word-count`，所以 JS 插件之間的順序跟載入順序無關。
3. 同一個插件內的註冊順序。

```rust
ctx.on::<ToolBefore>(handler); // 優先權 0，沒有時限

let opts = HandlerOpts { priority: -10, ..Default::default() };
ctx.on_with::<ToolBefore>(opts, handler); // 比預設早執行

#[derive(Default)]
pub struct HandlerOpts {
    pub priority: i32,
    pub timeout: Option<Duration>, // None 表示沒有時限
}

/// 攔截事件的 handler 回傳這兩種之一。
pub enum Intercept<E> {
    Continue(E),      // 交給下一個 handler，可以先改寫事件
    Reject(Rejected), // 拒絕，後面的 handler 不再執行
}
```

沒有「接受並跳過後面 handler」這種結果。一個 handler 要讓後面的 handler 不介入，就在事件上留下記號，由後面的 handler 自己判斷。這樣稽核、改寫參數這類 handler 不會被別的插件跳過。

## 寫插件時的三條規則

- 建立資源後的下一行就登記 effect，兩者之間不能有 `.await`。
- Dispose 是明確的 async 階段，不依賴 `Drop`。
- 長時間的工作一律用 `ctx.spawn`，不用 `tokio::spawn`。
