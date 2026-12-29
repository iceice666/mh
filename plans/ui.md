# UI

GUI 也是插件：`ui-shell` 開視窗並管理 slot，其他 UI 插件把自己的貢獻註冊進 slot。Agent 端的插件碰不到 `ui-shell`，它們的 Command 和 StatusItem 透過 `UiRegistry` 送過來。UI contract 不含任何 GUI 框架的型別，gpui 的型別只出現在名稱以 ui- 開頭的插件裡。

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

Slot 是一個字串 key。任何插件都能宣告新的 slot，例如檔案樹插件宣告自己的右鍵選單。

```rust
pub trait UiShell: Send + Sync {
    fn declare_slot(&self, slot: SlotKey, kind: SlotKind) -> Result<()>;
    fn contribute(&self, slot: SlotKey, item: Contribution, on_action: ActionHandler)
        -> Result<ContributionId>;
    fn remove(&self, id: ContributionId);
}
```

插件在 `contribute` 之後立刻用 `ctx.effect` 登記 `remove`。插件卸載時，它的畫面就從 slot 消失。

- Action 透過 `contribute` 時給的 `on_action` 送回插件。
- 貢獻可以早於 slot 的宣告。Shell 先收著，等 slot 宣告後才顯示。
- 兩個 Command 用同一個快捷鍵時，先註冊的生效，後註冊的記一筆警告。Client 本機的 Command 一律優先於從 `UiFeed` 來的。

## 三種貢獻

| 種類 | 內容 | 誰能提供 |
| --- | --- | --- |
| View | 一塊原生畫面 | In-tree 的 Rust 插件 |
| Command | Id、標題、快捷鍵，觸發一個 Action | Rust 和 JS 插件 |
| StatusItem | 一段文字，可以附帶一個 Action | Rust 和 JS 插件 |

Action 是可序列化的 id 加 JSON payload，再加上觸發時使用者正在看的 session id（可能沒有）。UI 把 Action 送回註冊它的插件。Command 和 StatusItem 是純資料，所以 JS 插件在沒有描述式 UI 的情況下也能加按鈕和狀態。

## Agent 端插件的貢獻

Agent 端的插件，包括所有 JS 插件，可能跑在沒有視窗的 server 上。它們用 `UiRegistry` 註冊 Command 和 StatusItem，client 用 `UiFeed` 拿到內容並顯示。

```rust
/// Local。給 agent 端的插件用。
pub trait UiRegistry: Send + Sync {
    fn add(&self, item: DataContribution, on_action: ActionHandler) -> Result<ContributionId>;
    fn update(&self, id: ContributionId, item: DataContribution) -> Result<()>;
    fn remove(&self, id: ContributionId);
}

/// 可遠端。給 ui-shell 用。
#[async_trait]
pub trait UiFeed: Send + Sync {
    /// 先送一份完整的快照，再送之後的變更。
    async fn subscribe(&self) -> Result<UiFeedStream>;
    async fn invoke(&self, id: ContributionId, action: Action) -> Result<()>;
}

pub enum DataContribution {
    Command(Command),
    StatusItem(StatusItem),
}
```

- 兩個 trait 都由 `contrib-core` 提供，它在 `desktop` 和 `server` 裡。`remote` 的 `UiFeed` 由 `rpc-client` 代理。
- `ui-shell` 需要 `UiFeed`，把收到的項目跟本機的貢獻顯示在一起。所以 `desktop` 和 `remote` 走同一條路。
- Command 在哪裡註冊，就在哪裡執行。用 `UiRegistry` 註冊的在 agent 那一端執行；用 `UiShell` 註冊的在 client 執行，例如 `ui-auth` 的登入。
- 插件在 `add` 之後立刻用 `ctx.effect` 登記 `remove`。JS 插件由 `js-host` 代為登記，`on_action` 是一個 callback。
- 插件卸載後才送到的 `invoke` 回傳「找不到」的錯誤。
- StatusItem 是全域的，不分 session。所有連上的 client 看到的內容相同。

## 兩層 crate

- `contracts/ui`：`UiShell`、`UiRegistry`、`UiFeed`、slot key、貢獻的中繼資料、Action。沒有框架型別，所以 `server` 也能依賴它。
- `ui-native-api`：View 工廠的型別，綁定 gpui。只有 in-tree 的畫面插件依賴它。

## 執行緒

- UI 跑在主執行緒，mh runtime 跑在 tokio 上。
- UI 插件的 `apply` 在 runtime 這邊執行，把 View 工廠交給 shell；工廠在 UI 執行緒上被呼叫。
- View 只透過 `AgentService` 和事件訂閱拿資料，不碰其他插件的狀態。

## 第一版的 UI 插件

| 插件 | Slot | 內容 |
| --- | --- | --- |
| `ui-chat` | `workspace.tabs` | 對話、輸入框、核准提示 |
| `ui-sessions` | `sidebar.left` | Session 清單 |
| `ui-status` | `statusbar` | 模型、context 用量、花費 |
| `ui-auth` | — | 登入 Command，見[在 server 上登入](llm-auth.md#在-server-上登入) |

第一版只用到 `workspace.tabs`、`sidebar.left`、`statusbar` 三個 slot。其餘三個有宣告，但沒有插件往裡面放東西。終端機和檔案樹的插件不在第一版，本機和遠端都一樣。

串流對話、markdown、diff 和終端機一律是原生元件。之後即使有描述式 UI，這四樣也不改。

## GUI 框架：gpui

GUI 用 gpui，從 crates.io 上的 0.3 開始。

- `ui-native-api` 把 View 工廠定義成「在 UI 執行緒上建立一個型別抹除過的 gpui view」。確切的簽名以 gpui 0.3 的 API 為準。
- 每個 UI 插件持有自己的 entity 和狀態。Shell 只持有各 slot 裡的 view，不知道插件內部的型別。
- gpui 有自己的 executor，不是 tokio。mh runtime 跑在自己的 tokio 執行緒上；UI 插件用 channel 收 `AgentService` 的事件，再回到 gpui 的主執行緒更新 entity。
- 串流對話裡的每一則訊息是一個獨立的 entity，新的 token 只讓那一則訊息重畫。
- gpui 還在 1.0 之前，每一版都可能有 breaking change。版本釘在確切的版號，升級當成一次獨立的修改。
- 元件庫用 GPUI Kit（gpui-component）。Dock、virtual list、markdown 和 diff 都用它的元件，不自己寫。它的版本跟 gpui 一起釘住。

[里程碑的步驟 4](milestones.md#4-gui) 一開始先確認兩件事，再寫其餘的 UI 插件：

- 三個 slot 的 shell 能在執行期加入和移除 view。
- 對話有 5,000 則訊息時，捲動和串流的 frame time 第 95 百分位不超過 16 毫秒。這個門檻是建議值。

## 之後才做

- 描述式 UI：一份固定的元件 catalog，JS 插件只能用 catalog 裡的元件組畫面。
- TUI 和 Web 前端。
