# Service contract

Contract 是放在 `contracts/` 底下的獨立 crate，只有 trait 和資料型別，包括事件型別。插件依賴 contract，不依賴彼此。定義事件或 registry 的 contract 依賴 `mh-core`，見[依賴規則](architecture.md#repository-結構)。Contract 分成 local 和可遠端兩種。

|  | Local | 可遠端 |
| --- | --- | --- |
| 參數與回傳值 | 任何 Rust 型別，可以傳 handle | 全部要能用 serde 序列化 |
| 錯誤 | 由 contract 自己決定 | 每個方法回傳 `Result`，錯誤型別要能表示傳輸失敗 |
| 串流 | 可以回傳 `Stream` | 用訂閱：有 `seq` 的用游標接續，沒有的每次先送一份快照。不把單次呼叫的結果做成串流 |
| 第一版的例子 | `Llm`、`LlmProtocols`、`ToolRegistry`、`SessionStore`、`AgentRegistry`、`Approvals`、`Credentials`、`UiShell`、`UiRegistry` | `AgentService`、`AuthService`、`UiFeed` |
| 步驟 7 和 8 加的 | `Connections`、`Questions` | `WorkspaceService`、`TerminalService` |

## Service 的名稱

每個 Service 有一個固定的字串名稱，是 contract crate 裡的一個常數。格式是「contract 的目錄名.角色」。Profile 的匯出清單、JS 插件的 `requires`、RPC 的 method 前綴都用這個名稱。

| 名稱 | Contract |
| --- | --- |
| `agent.service` | `AgentService` |
| `agent.registry` | `AgentRegistry` |
| `agent.approvals` | `Approvals` |
| `auth.service` | `AuthService` |
| `auth.credentials` | `Credentials` |
| `llm.service` | `Llm` |
| `llm.protocols` | `LlmProtocols` |
| `tools.registry` | `ToolRegistry` |
| `tools.jobs` | `ShellJobs`，A3；本地由 `tool-shell` 提供，遠端是可選的 `export`，見[背景命令](remote.md#背景命令) |
| `session.store` | `SessionStore` |
| `ui.shell` | `UiShell` |
| `ui.registry` | `UiRegistry` |
| `ui.feed` | `UiFeed` |
| `workspace.service` | `WorkspaceService`，步驟 7 |
| `terminal.service` | `TerminalService`，步驟 7 |
| `agent.questions` | `Questions`，步驟 8 |

Rust 插件之間不用這個名稱。Manifest 用的是從 trait 型別來的 [`ServiceKey`](runtime-core.md#plugin-介面)。`session.deleted` 也不是 Service，是 `contracts/tools` 的通知事件：`agent-default` 刪除 session 時發出，`tool-shell` 和 `tools-core` 用它清理。`ui-native-api` 的 [`ViewHost`](ui.md#slot) 只有 Rust 的畫面插件會用，所以沒有字串名稱。步驟 7 的 [`Connections`](remote.md#切換機器) 是用事件交出來的，不是 Service，也沒有名稱。

## Registry

需要多個實作並存的東西透過 registry Service 註冊：tool、agent 定義、UI 貢獻、LLM 協定。Registry 的註冊方法都是同一個形狀。

- 第一個參數是註冊者的 `&Context`。Registry 用它登記撤銷，註冊者的 scope 結束時項目自動移除。註冊者不用自己寫 `ctx.effect`，registry 也沒有 `unregister`。
- 項目裡會被呼叫的程式是 [`Callback`](runtime-core.md#callback)。註冊者卸載時，正在執行的呼叫被取消。
- 要提早移除某一項，就在一個子 scope 裡註冊，再 dispose 那個子 scope。UI 貢獻另外有 `remove`，因為狀態列的項目常常要單獨拿掉。

## RPC 的巨集

第一版不寫 proc macro。可遠端的 contract 有三個，其中 `AuthService` 和 `UiFeed` 很小，所以 client stub 和 server dispatcher 先手寫。等第四個可遠端的 contract 出現，再把重複的部分抽成 `#[service(remote)]`。巨集的形狀可以參考 remoc 的 `#[rtc::remote]`。

步驟 7 的 [`WorkspaceService`](workspace.md#workspaceservice) 就是第四個。所以步驟 7 寫了這個巨集，用它寫兩個新的 contract，原本手寫的三個之後再換過去。

寫出來的跟原本想的不一樣，是一個宣告式的巨集 `remote_service!`，不是 proc macro：

- 它在 `crates/rpc-protocol`。Contract 的 crate 只能依賴 `mh-core`，而 stub 和 dispatcher 要用 `rpc-protocol` 的型別，所以產生的程式只能放在這裡。「放在哪個 crate」這個未決問題就這樣定了。
- 用法是在 `rpc-protocol` 裡把方法列一次：`call "名稱" 參數的型別 => 方法(參數) -> 回傳值;`，沒有 `seq` 的訂閱寫 `stream`。它產生每個方法的參數 struct、`Method` 的實作、server 用的 `serve(&dyn Trait, method, params)`，以及 `impl Trait for Remote<C: Caller>`。
- 方法的清單因此寫兩次：trait 一次，巨集一次。兩邊不一致時編譯不過，因為產生的 `impl` 對不上 trait。Proc macro 可以只寫一次，代價是多一個 crate 和 `syn`。四個 contract 還不值得。
- `Caller` 由 `rpc-client` 實作：`call` 送一個請求，`follow` 是斷線後會自己重新訂閱的串流。
- 沒有 `seq` 的訂閱在 server 那一端的串流結束時跟著結束，例如終端機的 shell 結束了。有 `seq` 的訂閱，也就是 session 的事件，還是手寫的。

## 版本

第一版沒有 tree 以外的 Rust 插件，所以 contract crate 沒有需要保證相容的對象。真正要顧相容的是遠端協定、磁碟上的事件 log 和 JS 插件的介面。

| 介面 | 規則 |
| --- | --- |
| Contract crate | 都在同一個 workspace，跟著 mh 的版本走，不各自算 semver |
| 遠端協定 | 連線時交換一個協定版本號，不相容就拒絕連線，不嘗試降級 |
| 事件 log | 資料庫記一個 schema 版本，每筆事件存種類和 JSON。平常只做相容的修改：新增事件種類、新增有預設值的欄位。不相容的修改要附 migration，啟動時執行 |
| JS 插件的介面 | `js/types` 有一個整數的 API 版本。JS 插件在 manifest 的 `api` 寫自己用的版本 |
| Profile | 沒有版本號，靠「不認識的欄位就啟動失敗」把關 |

- 資料庫的 schema 版本比 mh 新時，拒絕啟動。
- 讀到不認識的事件種類時跳過並記 log，session 仍然打得開。
- `js-host` 不支援插件寫的 API 版本時，載入失敗並指出兩邊的版本。

## 給 JS 插件的介面

JS 插件拿到的是 `ctx` 物件，上面有 `require`、`on`、`effect` 和 `spawn`，意思跟 Rust 的 primitive 相同。其他的沒有：`provide` 是因為 JS 插件跑在子 scope 裡，`callback` 由 `js-host` 自動處理，`emit` 和 `child` 第一版用不到。`ctx.require(name)` 回傳的是 `js-host` 裡手寫的包裝，不是自動產生的。

| Service 的名稱 | 對應的 contract | JS 能做的事 |
| --- | --- | --- |
| `tools.registry` | `ToolRegistry` | 註冊 tool |
| `agent.registry` | `AgentRegistry` | 註冊 agent 定義 |
| `ui.registry` | `UiRegistry` | 加 Command、StatusItem 和 Panel |

- 第一版的 JS 插件不能呼叫 `Llm`、`SessionStore` 和 `AgentService`。
- JS 能監聽的事件是 `context.build`、`tool.before` 和 `tool.after`。這三個事件型別要能用 serde 轉成 JSON 再轉回來。
- Tool 的 `run` 和事件 handler 是 Rust 呼叫 JS。`js-host` 替每個 JS 函式建立一個綁在子 scope 上的 `Callback`；Rust 這邊呼叫它時，請求透過插件的 channel 送到 JS，JS 回傳的 Promise 完成後把結果送回來。
- 跨過邊界的參數和回傳值都是 JSON。欄位在 JS 這邊用 camelCase，呼叫的參數叫 `args`。`context.build` 的 `messages` 例外，它就是事件 log 的格式。確切的形狀在 `js/types/index.d.ts`。
- 每多開放一個 contract 或事件給 JS，就在 `js-host` 裡多寫一份包裝。包裝多了再考慮自動產生。
- 步驟 6 之後 tool 的 `sideEffect` 多一個值 `"files"`，`tool.before` 的事件多了 `mode` 和 `rules`，見[模式和記住的規則](agent.md#模式和記住的規則)。這些都是相容的新增，API 版本不變。
