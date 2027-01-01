# Remote 協定

遠端的主要邊界是 `AgentService`。Client 這邊的 `rpc-client` 插件提供一個代理實作，UI 插件分不出 agent 是在本機還是在另一台機器。

標著步驟 6、7 的內容是 [2026-12-30 重新設計 GUI](decisions.md#2026-12-30-重新設計-gui-之後)之後的規格，還沒實作。

[手機遙控](remote-control.md#架構)已實作 RC1～RC3，需另行[設定配對](profiles.md#手機遙控)。手機版不經過 `rpc-client`：daemon 裡的 `remote-web` 直接用同一個 `AgentService`，以 HTTP JSON 和 SSE 提供有限的操作。它沿用下面的重送和重連語意，但有自己的裝置認證，不改桌面 RPC 的握手和匯出清單。

## 兩個插件

| 插件 | 需要 | 提供 | 做什麼 |
| --- | --- | --- | --- |
| `rpc-server` | `export` 列出的 Service，最多是 `AgentService`、`AuthService`、`UiFeed`；步驟 7 加 `WorkspaceService` 和 `TerminalService` | — | 開一個 listener，把請求轉給本機的 Service |
| `rpc-client` | — | `AgentService`、`AuthService`、`UiFeed`；步驟 7 加 `WorkspaceService` 和 `TerminalService` | 連到 server，把方法呼叫轉成請求；發出連線狀態的事件；步驟 7 起管[連線的清單](#切換機器) |

Server 只匯出 profile 裡明確列出的 Service。第一版這張清單最多三個：`AgentService`、登入用的 `AuthService`、UI 貢獻用的 `UiFeed`。步驟 7 加上[檔案和終端機](#檔案和終端機)的兩個，最多五個；A3 再加一個可選的 [`tools.jobs`](#背景命令)。`rpc-server` 的 `requires` 只包含有匯出的 Service，所以沒有 `contrib-core` 的 profile 不匯出 `ui.feed` 就能啟動。

WebSocket 的升級請求就是握手。Client 在 `mh-protocol` header 帶自己的協定版本，server 在回應的 `mh-protocol` 帶自己的版本，在 `mh-services` 列出匯出的 Service，用逗號分開。Client 呼叫沒有匯出的 Service 時，`rpc-client` 的代理直接回傳 `not_exported`，不送出請求。`ui-shell` 遇到 `UiFeed` 沒有匯出，就當成沒有任何遠端貢獻；`ui-auth` 的登入 Command 則顯示錯誤。

## 連線

- Transport：WebSocket。一條連線上同時跑多個請求和多個訂閱。
- 編碼：JSON，方便用手除錯。
- 認證：bearer token，放在 WebSocket 升級請求的 `Authorization` header。不對就回 401，client 會繼續重試，每次重讀檔案，所以換 token 不用重開 client。
- Token 放在 `token_file` 指的檔案，沒寫就是設定目錄下的 `token`。`rpc-server` 啟動時沒有這個檔案就產生一個，權限 `0600`；使用者把它的內容複製到 client 那一端。
- 加密：mh 自己不做 TLS，交給 Tailscale 或 SSH tunnel。
- Client 每 10 秒送一個 ping。任何一邊 30 秒沒有收到任何位元組就當成斷線，因為網路被切斷時 TCP 自己不會說。算位元組而不是算訊息，所以很慢的大訊息不會被誤判。
- 重連的間隔從 0.5 秒開始加倍，最多 15 秒。連線和握手合起來最多 10 秒。
- `rpc-server` 預設只綁 `127.0.0.1`。要綁其他位址，得在設定裡明確寫出來。
- 協定版本是 `4`，`UiFeed` 新增了 Panel。Client 和 server 的版本必須相同，兩邊需一起升級。

## 訊息格式

```json
{"id": 7, "method": "agent.service.prompt", "params": {}}
{"id": 7, "result": {}}
{"id": 7, "error": {"code": "session_busy", "message": "..."}}
{"sub": 3, "event": {}}
{"sub": 3, "end": "closed"}
```

- Method 的前綴是 [Service 的名稱](contracts.md#service-的名稱)。
- 錯誤的 `code` 是 contract 的錯誤型別裡那個 variant 的名稱。Variant 帶著資料時多一個 `data`，例如 `already_resolved` 的原本答案。協定自己的錯誤有 `not_exported`、`too_large`、`unknown_method`、`invalid_params` 和 `too_many_requests`。
- Contract 的錯誤型別不認識的 `code`，client 當成傳輸錯誤。
- `subscribe` 的回應帶一個訂閱編號 `sub`，之後的事件用它標記。取消訂閱是一個普通的請求 `rpc.unsubscribe`，參數是 `sub`。
- 單一訊息的大小上限建議 16 MB。超過上限的請求回傳 `too_large`，連線不中斷。超過 64 MB 的訊息不讀完，直接斷線。
- 一條連線上同時最多 1024 個請求和訂閱，超過的回傳 `too_many_requests`。
- 上限要容得下最大的一筆 durable 事件，不然訂閱會卡在那一筆。使用者貼上的長文，或帶著推理區塊的 `AssistantMessage`，都可能超過 1 MB。
- 所以每一種 durable 事件的大小都要有界：`prompt` 的輸入上限建議 4 MB，本機呼叫也一樣；`ToolResult` 會截斷；`AssistantMessage` 受模型的輸出上限限制。16 MB 另外留了事件其他欄位和 JSON 編碼的空間。
- `watch_sessions` 的快照一筆 session 一則訊息，不會因為 session 多而超過上限。
- 每條連線有一個有界的送出佇列。網路太慢讓佇列滿了，server 就先不向 `AgentService` 要新的事件，等有空位再要。落後的部分由 `AgentService` 的訂閱補上：durable 事件從 log 讀，漏掉的 live 事件換成一份快照。所以 server 不用因為 client 太慢而結束訂閱。
- Client 這邊，每個訂閱最多留 64 MB 還沒被讀走的事件。超過時 `rpc-client` 只結束這個訂閱，等留著的事件都被讀走，再從最後的 `seq` 重新訂閱。同一條連線上的其他請求和訂閱不受影響。
- `UiFeed` 和 `watch_sessions` 的訂閱沒有 `seq`。每次訂閱先收到完整的內容；重新訂閱之後，用新的內容取代舊的。之後 `watch_sessions` 送變更，`UiFeed` 每次送整份清單。
- 斷線時 `rpc-client` 不撤回 `AgentService`。進行中的呼叫回傳傳輸錯誤，訂閱暫停；斷線期間的新呼叫也立刻回傳傳輸錯誤，不排隊。它在內部重連，連上後從最後的 `seq` 接續。UI 插件不會因為斷線被卸載，輸入到一半的文字不會消失。
- 重連後 server 回 `CursorAhead` 時，`rpc-client` 在串流裡送出 [`Reset`](agent.md#agentservice)，再從頭訂閱。UI 插件不用自己處理重連。

## 連線狀態

`rpc-client` 在連線狀態改變時發出通知事件 `remote.link`，型別放在 `contracts/remote`。

| 狀態 | 意思 |
| --- | --- |
| 已連線 | 握手完成，版本相符 |
| 重連中 | 沒有連線，`rpc-client` 正在重試；帶著斷線的時間和原因 |
| 版本不符 | 握手被拒絕，不會再重試；帶著兩邊的版本 |

`ui-status` 把狀態顯示在狀態列。它只依賴 `contracts/remote`，不依賴 `rpc-client`。`desktop` 沒有遠端的連線，狀態列就不顯示這一項。

事件只說狀態的改變。`rpc-client` 等第一次連線有結果才提供 Service，第一個事件也在那時發出，所以比較晚啟動的插件會漏掉它。這種插件改用另一個通知事件 `remote.watch` 來問：它帶著一個 channel，`rpc-client` 回一個 `watch::Receiver`，裡面是目前的狀態和之後的每次改變。`ui-status` 用這個方法。插件只要 require 一個 `rpc-client` 提供的 Service，就一定比它晚啟動，問題不會沒有人聽到；`desktop` 沒有人回答。

`mh run` 在 turn 進行中也聽這個事件，把斷線和恢復印到 stderr。

## 失敗語意

| 情況 | 行為 |
| --- | --- |
| 請求逾時，建議 90 秒 | 回傳傳輸錯誤。Client 可以用同一個 `RequestKey` 重送 |
| 重複的 `prompt` | Server 用 `RequestKey` 辨認，回傳原本的 `TurnId`，不開新 turn |
| 重複的 `create_session` | Server 用 `RequestKey` 辨認，回傳原本的 `SessionId`，不開新 session |
| 斷線 | Server 上的 turn 繼續跑。Client 重連後從最後收到的 `seq` 重新訂閱 |
| 斷線時有等待中的核准 | 核准請求留在 log 裡，重連後會再看到 |
| `respond` 沒送到 | Client 重連後用同一個答案重送。重複的回答是安全的 |
| `cancel` 沒送到 | Client 重連後看到 turn 還在跑，由使用者再按一次 |
| `UiFeed::invoke` 逾時或斷線 | 回傳傳輸錯誤，不自動重送，因為 Command 不一定能安全地重複執行。由使用者決定要不要再按一次 |
| 呼叫沒有匯出的 Service | 回傳 `not_exported` |
| 協定版本不符 | 握手階段就拒絕，兩邊都顯示對方的版本 |

步驟 6 和 7 加的呼叫：

| 情況 | 行為 |
| --- | --- |
| 排隊或插話的 `prompt` 沒送到 | 用同一個 `RequestKey` 重送，不會多排一則 |
| `unqueue`、`rename_session`、`set_archived`、`set_mode`、`delete_session`、`remove_rule` 沒送到 | 重送。做第二次的結果跟做一次一樣 |
| `set_api_key` 沒送到 | 重送同一把 key |
| `create_worktree`、終端機的 `open` 沒送到 | 用同一個 `RequestKey` 重送，不會多開一個 |
| `revert`、`commit`、`restore` 逾時或斷線 | 回傳傳輸錯誤，不自動重送。Client 重新要 `changes`，讓使用者看到結果再決定 |
| 終端機的 `write` 逾時或斷線 | 回傳傳輸錯誤，不重送，因為同一段輸入送兩次就是打了兩次 |
| 斷線時有開著的終端機 | 終端機留在 server 上。重連後重新訂閱，先收到一份快照 |

`cli-run` 自己做到「可以重送」的部分：

- `create_session`、`prompt` 和 `subscribe` 遇到傳輸錯誤時，用同一個 key 每秒重試一次，最多 60 秒。`respond` 重試到成功為止。
- 一開始就連不上的 server 不重試，馬上印出原因。
- 在 client 按 Ctrl-C 會取消 server 上的 turn。0.8 秒內送不到，就說明 turn 還在 server 上跑。
- `rpc-client` 送出 `Reset`，表示 server 失去了最新的事件，`mh run` 以失敗結束。
- 遠端的 session 用 server 的預設工作目錄，也就是啟動 server 時所在的目錄。Client 這邊的目錄對 server 沒有意義。

## 檔案和終端機

檔案瀏覽和終端機需要各自的可遠端 contract，第一版沒有。所以第一版的 remote client 有對話、session 清單和狀態列，沒有遠端機器的檔案樹和 shell。

步驟 7 加上這兩個 contract：`WorkspaceService` 和 `TerminalService`，規格在 [workspace.md](workspace.md)。它們走同一條連線、同一種訊息格式：

- `rpc-server` 的匯出清單多兩個可以寫的名稱：`workspace.service` 和 `terminal.service`。沒寫就不匯出，對應的面板顯示說明。
- `WorkspaceService::watch` 和終端機的 `subscribe` 都是沒有 `seq` 的訂閱。前者只送訊號，後者每次訂閱先送一份快照。
- 終端機的位元組在 JSON 裡是 base64。
- 讀檔最多 1 MB，終端機的快照受回捲的行數限制，所以都放得進一則訊息。

## 背景命令

步驟 A3。執行端的 `tool-shell` 管理[背景命令](agent.md#背景命令)的狀態，遠端 client 只能讀和停。`ShellJobs` 是 `contracts/tools` 的本地 contract，`tools.jobs` 是它經過 RPC 的名字；和 `workspace.service`、`terminal.service` 一樣是 `rpc-server` 的 `export` 可以列出的可選能力。內建的 `server` 沒有列它。

- 方法：`tools.jobs.list(session)`、`tools.jobs.read(session, job, cursor)`、`tools.jobs.stop(session, job)`，以及沒有序號的訂閱 `tools.jobs.watch(session)`。
- `watch` 每次訂閱（包括斷線後 `rpc-client` 自動重新訂閱）都先送一份 `Snapshot(Vec<JobInfo>)`，再送 `Changed(JobInfo)` 和 `Removed(JobId)`。Client 用 id 對齊自己記得的 cursor，先換掉清單，再從每個工作的 cursor 呼叫 `read` 補回斷線期間的輸出。結束狀態也在 snapshot 裡。`read` 以 cursor 定址，重讀不會重複；逾時或斷線後用同一個 cursor 重送是安全的。
- 重試不會重複啟動：啟動只透過模型呼叫 `shell_start`，而 turn 的 `prompt` 重送用原本的 `RequestKey`，不會再呼叫模型一次；job id 不重用，所以 snapshot 裡出現的 id 一定是原本那個工作。`stop` 重送得到同一個終態，停兩次或兩個 client 同時停都只有一個終態。
- 工作的狀態只存在執行端。工作結束只改工作的狀態，不寫 session 事件、不自動開下一個 turn；client 要靠 `watch`、`list` 和 `read` 才知道。
- Server 沒有匯出 `tools.jobs`，或舊的 server 不認識這個 Service 時，`rpc-client` 的代理直接回傳 `not_exported`，視窗不顯示背景命令的區塊。`rpc-client` 另外回答 `remote.services` 事件：它回一個 `watch::Receiver<Vec<String>>`，內容是 handshake 的 `mh-services` 清單，連線中斷時是空的，重連或換 server 後再更新。能力靠這份清單廣告，所以協定版本不變：舊 client 會忽略多出來的名字，新 client 對沒有這個名字的 server 得到 `not_exported`。
- `rpc-client` 的 `ShellJobs` 代理總是提供（`provides`），就像 `WorkspaceService` 和 `TerminalService`；沒有匯出時呼叫才會失敗。`JobsWatch`（`tools.jobs` 的本地事件）由 `rpc-client` 回答，讓視窗拿到這個代理；`desktop` 由 `tool-shell` 回答。

## 切換機器

步驟 7。一個視窗一次看一台機器，可以在視窗裡換。Contract 不用改。

```rust
/// Local，在 contracts/remote。由 rpc-client 交出來。
#[async_trait]
pub trait Connections: Send + Sync {
    fn list(&self) -> Vec<Connection>;
    fn current(&self) -> watch::Receiver<ConnectionName>;
    /// 斷開現在的連線，連到另一台。
    async fn switch(&self, name: ConnectionName) -> Result<(), ConnectionsError>;
    fn add(&self, connection: Connection) -> Result<(), ConnectionsError>;
    fn remove(&self, name: &ConnectionName) -> Result<(), ConnectionsError>;
}

pub struct Connection {
    pub name: ConnectionName,
    pub url: String,
    pub token_file: PathBuf,
}
```

- 清單存在 client 設定目錄的 `connections.toml`，每一筆有自己的 token 檔案。Profile 裡 `[plugin.rpc-client]` 的 `url` 是其中名稱叫 `default` 的那一筆。
- UI 插件不用 `require` 拿 `Connections`，不然它們在 `desktop` 會停在 Pending。`rpc-client` 用跟 [`remote.watch`](#連線狀態) 一樣的方式交出它：通知事件 `remote.connections` 帶著一個 channel，`rpc-client` 回一個 `Arc<dyn Connections>`。
- `desktop` 的 agent 跟視窗在同一個 process，沒有 `rpc-client`，問題沒有人回答，視窗就不顯示切換。
- 要在同一個視窗切本機和遠端，本機那一台跑成 [daemon](profiles.md#daemon)，視窗用 `remote`，本機是清單裡的一筆。
- 對 UI 插件來說，切換像一次斷線再連上，只是連上的是另一台：`rpc-client` 不撤回 Service，進行中的呼叫回傳傳輸錯誤，`watch_sessions` 和 `UiFeed` 收到新的一份，原本那一台的 session 的訂閱以 `NotFound` 結束。
- `ui-shell` 在切換時把正在看的 session 設回沒有。[視窗的狀態](ui.md#視窗的設定和狀態)裡的草稿和未讀照連線的名稱分開存。
- 原本那一台上的 turn 繼續跑，跟斷線時一樣。切回去時從頭訂閱，對話沒有缺少。
- `remote.link` 的事件多帶連線的名稱。新的那一台版本不符時，狀態列照常顯示，可以切回去。
- 握手、token 和重連的規則都不變。

做出來之後補上的細節：

- `switch` 設好目標就回傳，不等連上。連線怎麼樣了看 `remote.link`。沒有 token 檔案的那一筆切不過去，原本的連線留著。`default` 和正在用的那一筆不能移除。
- `LinkChanged` 變成 `{ connection, state }`，原本的三種狀態搬到 `LinkState`。切換時 `rpc-client` 先送一則新連線名稱的 `Reconnecting`，等所有 handler 跑完才開始連新的那一台。`ui-shell` 就在這個 handler 裡換掉視窗的狀態，所以新機器的東西到的時候，舊機器的狀態已經收起來了。
- 版本不符不再結束所有的訂閱。以前它們永遠結束，因為沒有別台可以換；現在它們等到使用者切到另一台。
- 每次開視窗都從 `default` 開始，不記上次切到哪一台。`mh run --profile remote` 也用同一份 profile，記住的話它會默默連到別台。
- Session 清單的快照沒有「開始」的記號，訂閱的人分不出哪些 session 屬於新的一份。所以重新訂閱之後，`rpc-client` 在第一份快照結束之前，替不在裡面的 session 補上 `Removed`；`agent-default` 落後重送快照時也一樣。這修掉了斷線期間被刪掉的 session 留在清單上的問題，切換機器時也靠它把清單換掉。協定沒有改。
- `connections.toml` 讀不懂時，清單只有 `default`，而且不寫回去，免得蓋掉使用者的內容。
- 視窗的狀態照「地點」分開存：`UiShell::place()` 是連線的名稱，`default` 和本機都是空字串，用原本的 key；其他連線的 key 後面加 `@名稱`。有記東西的插件在地點變了之後重讀一次。
