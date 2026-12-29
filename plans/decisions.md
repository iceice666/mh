# 決策狀態

標成「建議」的項目還在等確認。狀態可以直接在表格裡改。

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| 與原專案的關係 | 重寫，不沿用原 mh 的程式碼 | 已定案 |
| JS 引擎 | QuickJS，不用 MicroQuickJS | 已定案 |
| 核心語言與 async | Rust，tokio | 已定案 |
| QuickJS 綁定 | rquickjs（QuickJS-NG） | 已定案 |
| Rust 插件的載入方式 | 靜態連結，由 profile 選擇啟用 | 已定案 |
| Runtime 的來源 | 自己寫 Cordis 模型的小子集，不依賴 cordis-rs | 已定案 |
| 第一版的 primitive | provide、require、effect、spawn、on、emit、child | 已定案 |
| 遠端邊界 | `AgentService`、登入用的 `AuthService`、UI 貢獻用的 `UiFeed` | 已定案 |
| Session 儲存 | Append-only 事件 log，存 SQLite | 已定案 |
| UI contract | 不露出任何 GUI 框架的型別 | 已定案 |
| 第一版的畫面插件 | 只收 in-tree 的 Rust 插件 | 已定案 |
| GUI 框架 | gpui | 已定案 |
| 遠端的 transport、編碼、認證 | WebSocket、JSON、bearer token | 已定案 |
| LLM provider | OpenAI、Anthropic、OpenCode Zen、OpenCode Go；三種 API 協定 | 已定案 |
| OpenAI 的認證 | API key 和 Sign in with ChatGPT 都支援 | 已定案 |
| Tool 核准 | 預設只問有副作用的 tool；auto mode 由使用者自己的插件提供 | 已定案 |
| Agent 定義 | 由插件註冊 | 已定案 |
| JS 插件的語言 | JavaScript 和 TypeScript | 已定案 |
| TypeScript 轉譯器 | oxc | 已定案 |
| JS 插件的執行緒 | 每個插件一條 | 已定案 |
| 檔案位置 | 照 XDG 目錄，macOS 也一樣 | 已定案 |
| 多 agent | 第一版的 AgentService 就留位置 | 已定案 |
| Server 上的 ChatGPT 登入 | 照 OpenAI 文件：在本機登入後把憑證匯入 server | 已定案 |
| 登入流程的位置 | 函式庫 `crates/siwc`；`auth-siwc` 只保管憑證；GUI 的登入 Command 由 `ui-auth` 提供 | 已定案 |
| 憑證的持有者 | 一份憑證只有一台機器持有；交給 server 的憑證每次重新登入取得 | 已定案 |
| Agent 端插件的 UI 貢獻 | 用 `UiRegistry` 註冊、用 `UiFeed` 送到 client；Command 在哪裡註冊就在哪裡執行 | 已定案 |
| 登入憑證的儲存 | 存成檔案，不用系統的 keychain | 已定案 |
| gpui 的元件庫 | GPUI Kit（gpui-component） | 已定案 |
| 事件 handler 的順序 | 明確的優先權 | 已定案 |
| 子 scope | 第七個 primitive child，給 js-host 用 | 已定案 |
| Tool 核准的表達方式 | 事件上的 approval 欄位；Intercept 只有 Continue 和 Reject | 已定案 |
| Programmatic tool calling | 留在第一版，由 ptc-quickjs 提供 | 已定案 |
| Contract 和核心的依賴 | Contract 可以依賴 `mh-core`，反向禁止；沒有事件的 contract 不依賴 | 已定案 |
| 事件模式 | 用 `Event::Mode` 宣告，是 `Notification` 或 `Interception` | 已定案 |
| 事件 handler 的時限 | 核心預設不設，由 `on_with` 選填；JS handler 由 `js-host` 管 | 已定案 |
| 操作 runtime 的介面 | `Runtime` 型別，只給 host 用，不放進 `ctx` | 已定案 |
| 插件的設定 | 由建構函式接收，核心不經手 | 已定案 |
| Handler 的生效和取消 | `apply` 成功後才生效；dispose 時直接取消，攔截事件視為拒絕 | 已定案 |
| Task 的取消 | 先觸發 token，寬限時間過後才 abort；dispose 的時限每個 scope 各自計算 | 已定案 |
| 子 scope 的啟用和結束 | 先暫存，用 `activate` 啟用、`dispose` 單獨結束 | 已定案 |
| Rust toolchain | 全部由 `flake.nix` 定義，不用 `rust-toolchain.toml` | 已定案 |

## 未決問題

第二階段開工前要決定：

- `mh-profile`、`mh-cli`、`tools-core` 沒有列在任何里程碑裡，要排進哪一步？
- 步驟 2 只有命令列，但 shell tool 永遠要核准。使用者在命令列怎麼回答核准請求？
- Session 的 agent 定義已經被卸載時，再對它 `prompt` 會怎樣？
- [給 JS 插件的介面](contracts.md#給-js-插件的介面)說 key 用 contract crate 的目錄名，但 `agents` 對應的目錄是 `contracts/agent/`。要改 key、改目錄名，還是改規則？

各節裡寫明是建議的做法和數字，還在等確認。
