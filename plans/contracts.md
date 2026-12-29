# Service contract

Contract 是放在 `contracts/` 底下的獨立 crate，只有 trait 和資料型別，包括事件型別。插件依賴 contract，不依賴彼此。定義事件的 contract 依賴 `mh-core`，見[依賴規則](architecture.md#repository-結構)。Contract 分成 local 和可遠端兩種。

|  | Local | 可遠端 |
| --- | --- | --- |
| 參數與回傳值 | 任何 Rust 型別，可以傳 handle | 全部要能用 serde 序列化 |
| 錯誤 | 由 contract 自己決定 | 每個方法回傳 `Result`，錯誤型別要能表示傳輸失敗 |
| 串流 | 可以回傳 `Stream` | 用帶游標的事件訂閱，不用回傳值 |
| 第一版的例子 | `Llm`、`ToolRegistry`、`SessionStore`、`UiShell`、`UiRegistry` | `AgentService`、`AuthService`、`UiFeed` |

## 第一版不寫 proc macro

可遠端的 contract 有三個，其中 `AuthService` 和 `UiFeed` 很小，所以 client stub 和 server dispatcher 先手寫。等第四個可遠端的 contract 出現，再把重複的部分抽成 `#[service(remote)]`。巨集的形狀可以參考 remoc 的 `#[rtc::remote]`。

## 版本

- Contract crate 照 semver 走。
- 遠端協定在連線時交換一個協定版本號，不相容就拒絕連線，不嘗試降級。

## 給 JS 插件的介面

JS 插件拿到的是 `ctx` 物件，上面有跟 Rust 同一組 primitive。`ctx.require(key)` 回傳的是 `js-host` 裡手寫的包裝，不是自動產生的。

| JS key | 對應的 contract | JS 能做的事 |
| --- | --- | --- |
| `tools` | `ToolRegistry` | 註冊 tool |
| `agents` | `AgentRegistry` | 註冊 agent 定義 |
| `ui` | `UiRegistry` | 加 Command 和 StatusItem |

- Key 用 contract crate 的目錄名。
- 第一版的 JS 插件不能呼叫 `Llm`、`SessionStore` 和 `AgentService`。
- Tool 的 `run` 和事件 handler 是 Rust 呼叫 JS。`js-host` 替每個 callback 配一個 id；Rust 這邊用 id 透過插件的 channel 呼叫，JS 回傳的 Promise 完成後把結果送回來。
- 跨過邊界的參數和回傳值都是 JSON。
- 每多開放一個 contract 給 JS，就在 `js-host` 裡多寫一份包裝。包裝多了再考慮自動產生。
