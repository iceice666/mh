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

## Primitive

| Primitive | 簽名（草案） | 作用 |
| --- | --- | --- |
| provide | `ctx.provide::<dyn T>(Arc<dyn T>)` | 註冊一個 Service；`apply` 成功回傳後才對外可見；scope 結束時自動撤回 |
| require | `ctx.require::<dyn T>() -> Arc<dyn T>` | 取得 manifest 宣告過的 Service；沒宣告就回傳錯誤 |
| effect | `ctx.effect(undo)` | 登記一個撤銷動作；scope 結束時反向執行 |
| spawn | `ctx.spawn(future)` | 啟動屬於這個 scope 的 task；scope 結束時取消 |
| on | `ctx.on::<E>(handler)`、`ctx.on_with::<E>(priority, handler)` | 監聽事件；handler 是 async；scope 結束時自動取消訂閱 |
| emit | `ctx.emit(event).await -> E::Output` | 發送事件，並等所有 handler 跑完 |
| child | `ctx.child(name) -> Context` | 開一個可以單獨 dispose 的子 scope；父 scope 結束時一併結束 |

`js-host` 用 `child` 替每個 JS 插件開一個能單獨 dispose 的 scope。載入另一個完整插件實例的 `mount` 延到有需要時再加。

## 生命週期

1. **Pending**：等 `requires` 裡的 Service 全部出現。
2. **Applying**：`apply` 執行中。這段期間 `provide` 的 Service 先暫存，別的插件看不到。
3. **Active**：`apply` 成功回傳，暫存的 Service 一次發布。
4. **Disposing**：先取消 task，再反向執行 effect，最後撤回 provide。整個階段有時限，建議 5 秒。
5. **Failed**：`apply` 回傳錯誤。已登記的 effect 反向執行，暫存的 Service 丟棄，不自動重試。

邊界情況：

- 啟動時先檢查 `requires` 有沒有循環。有就直接報錯並列出循環裡的插件，不讓它們停在 Pending。
- `apply` 進行中上游 Service 被撤回時，runtime 取消這次 `apply`，照 Failed 的方式撤銷，再讓插件回到 Pending。
- Dispose 超時時，runtime 記 log，並把這個插件標成「沒有乾淨結束」。Process 重啟前不再啟用它，避免兩份實例搶同一個 port 或資料庫。
- `spawn` 的 task 只會在 `.await` 的地方被取消。會長時間佔住執行緒的工作要自己檢查 cancellation token。

## Service 撤回

- 提供者要卸載時，runtime 先 dispose 所有 require 它的插件，再 dispose 提供者。這個順序是遞迴的。
- Service 再次出現後，Pending 中的消費者自動重新 `apply`。
- `require` 拿到的 `Arc` 只能放在 scope 擁有的東西裡：`apply` 的區域變數、`spawn` 的 task、自己 `provide` 的物件。
- Debug build 在提供者撤回後檢查 `Arc` 的 strong count。大於 1 就記一筆洩漏警告，列出當時的消費者。
- 一個 contract 同時只能有一個提供者，第二個 `provide` 回傳錯誤。需要多個實作並存的東西（例如 tool）透過 registry Service 註冊。

## 事件

事件型別自己宣告模式，`emit` 的回傳型別跟著模式走。

```rust
pub trait Event: Send + 'static {
    const NAME: &'static str;
    type Output;
}
```

| 模式 | handler 的執行方式 | `Output` | 用途 |
| --- | --- | --- | --- |
| 通知 | 依順序全部呼叫；handler 的錯誤和逾時只記 log | `()` | 狀態變化、UI 更新 |
| 攔截 | 依順序逐一呼叫；每個 handler 可以改寫事件或拒絕；handler 出錯或逾時視為拒絕 | `Result<E, Rejected>` | Tool 執行前的檢查、改寫 context |

`emit` 是 async，會等 handler 跑完。Handler 裡可以 `await`，例如等使用者核准，或等 JS 插件回覆。

Handler 的順序由三層決定，所以跟插件的啟動順序無關：

1. 優先權。數字小的先執行，預設是 0。
2. 插件名稱的字典序。
3. 同一個插件內的註冊順序。

```rust
ctx.on::<ToolBefore>(handler);                     // 優先權 0
ctx.on_with::<ToolBefore>(Priority(-10), handler); // 比預設早執行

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
