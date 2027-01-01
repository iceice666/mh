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
| 遠端邊界 | `AgentService`、登入用的 `AuthService`、UI 貢獻用的 `UiFeed`；步驟 7 再加兩個，見[重新設計 GUI 之後](#2026-12-30-重新設計-gui-之後) | 已定案 |
| Session 儲存 | Append-only 事件 log，存 SQLite | 已定案 |
| UI contract | 不露出任何 GUI 框架的型別 | 已定案 |
| 第一版的畫面插件 | 只收 in-tree 的 Rust 插件 | 已定案 |
| GUI 框架 | gpui | 已定案 |
| 遠端的 transport、編碼、認證 | WebSocket、JSON、bearer token | 已定案 |
| LLM provider | OpenAI、Anthropic、OpenCode Zen、OpenCode Go；三種 API 協定 | 已定案 |
| OpenAI 的認證 | API key 和 Sign in with ChatGPT 都支援 | 已定案 |
| Tool 核准 | 預設只問有副作用的 tool；步驟 6 起內建模式和記住的規則，見[重新設計 GUI 之後](#2026-12-30-重新設計-gui-之後) | 已定案 |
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
| 事件模式 | 用 `Event::Mode` 宣告，是 `Notification` 或 `Interception` | 已定案 |
| 操作 runtime 的介面 | `Runtime` 型別，只給 host 用，不放進 `ctx` | 已定案 |
| 插件的設定 | 由建構函式接收，核心不經手 | 已定案 |
| Handler 的生效和取消 | `apply` 成功後才生效；dispose 時直接取消，攔截事件視為拒絕 | 已定案 |
| Task 的取消 | 先觸發 token，寬限時間過後才 abort；dispose 的時限每個 scope 各自計算 | 已定案 |
| 子 scope 的啟用和結束 | 先暫存，用 `activate` 啟用、`dispose` 單獨結束 | 已定案 |
| Rust toolchain | 全部由 `flake.nix` 定義，不用 `rust-toolchain.toml` | 已定案 |

## 2026-12-29 的 review 之後

下面是 review 之後加進 spec 的選擇，全部還沒確認。前兩列取代了上表原本的兩列。其餘有幾列也改寫了各檔原本的做法，改之前的內容在 git 歷史裡。

Runtime 核心：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| Contract 和核心的依賴 | Contract 可以依賴 `mh-core`，反向禁止；沒有事件也沒有 registry 的 contract 不依賴。原本只寫「沒有事件」 | 建議 |
| 事件 handler 的時限 | 攔截事件預設不設，通知事件預設 5 秒；由 `on_with` 覆寫；JS handler 的時限由 `js-host` 用同一個欄位設定。原本兩種都不設 | 建議 |
| 第八個 primitive | 在已定案的七個之外加 `callback`：交給別的插件呼叫的程式都是 `Callback`（View 工廠除外），scope 結束時取消執行中的呼叫 | 建議 |
| Registry 的形狀 | 註冊方法收註冊者的 `&Context`，由 registry 登記撤銷；沒有 `unregister` | 建議 |
| `ServiceKey` | 從 trait 型別的 `TypeId` 來，contract crate 不用實作任何東西 | 建議 |
| `provide` 的檢查 | 全部靠 manifest：`start` 檢查重複的提供者，沒宣告的 key 回傳錯誤；子 scope 不能 `provide` | 建議 |
| Dispose 的順序 | 先把 Service 標成撤回中，等消費者結束，最後才釋放；超時後剩下的 effect 仍然執行，Service 仍然釋放 | 建議 |
| `Runtime` 回傳的時間點 | `start`、`enable`、`disable` 等 runtime 靜止才回傳；`add` 只能在 `start` 之前；插件並行 `apply`；轉換由 runtime 自己的 task 執行 | 建議 |
| Host 怎麼用 Service | 命令列前端也是插件（`cli-run`、`cli-auth`）；`Runtime` 沒有取得 Service 的方法 | 建議 |
| 執行期停用插件的入口 | `host-admin` 插件，建構時從 `mh-cli` 拿到 `Runtime`；用 `UiRegistry` 替每個插件註冊一個 Command；不列出停用後無法再啟用的插件 | 建議 |
| Panic | `apply` 和 handler 的 panic 當成錯誤；task 和 effect 的只記 log；callback 的記 log，呼叫者得到 `Gone` | 建議 |
| 拒絕的原因 | `Rejected` 分成 handler 拒絕、出錯、逾時、scope 結束四種 | 建議 |
| `emit` 進行中的 handler | `emit` 開始時決定要呼叫哪些；scope 已經結束的跳過 | 建議 |
| Service 的字串名稱 | 每個 Service 一個固定名稱，格式是「contract 目錄名.角色」；匯出清單、JS、RPC 共用 | 建議 |
| Contract 之間的依賴 | `auth`、`session` 在最底下，`tools`、`llm` 在中間而且互不依賴，`agent` 在最上面 | 建議 |
| 版本 | Contract crate 不各自算 semver；事件 log 和 JS 介面各有版本 | 建議 |

Agent 這一層：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| 核准的順序 | `approval-default` 排在所有預設優先權的 handler 後面 | 建議 |
| 核准的雜湊 | `Approved` 帶呼叫內容的雜湊，執行前核對；對不上就不執行 | 建議 |
| Handler 出問題時的 turn | 原因不是 handler 拒絕時，turn 以失敗結束，不把它當成拒絕交給模型；巢狀的呼叫也一樣 | 建議 |
| Tool 不能用時的 turn | `NotAllowed` 和 `Gone` 寫成錯誤的 `ToolResult`，turn 繼續 | 建議 |
| Tool 呼叫的流程 | 由 `tools-core` 的 `ToolRegistry::call` 負責；`run` 拿到 `ToolCx`；巢狀呼叫走同一條流程 | 建議 |
| `tool.after` 的模式 | 通知 | 建議 |
| `tool-fs` 的範圍 | `cwd` 底下，先解析 symlink；mh 自己的四個目錄一律拒絕 | 建議 |
| 截斷的 tool 輸出 | 用 `tools-core` 內建的 `read_output` 讀回 | 建議 |
| 資料目錄的鎖 | Session 資料庫和登入憑證只給一個 process 寫；`session-sqlite` 和 `auth-siwc` 各拿一把檔案鎖 | 建議 |
| 輸入的大小 | `prompt` 的輸入有上限，本機呼叫也一樣，讓每一筆 durable 事件都放得進一則遠端訊息 | 建議 |
| Log 的不變式 | 任何結束方式都補齊 `ToolResult` 和 `ApprovalResolved`；被中斷的回覆只留文字 | 建議 |
| `AssistantDelta` 的識別 | 第幾則回覆、第幾次嘗試、位移 | 建議 |
| Session 的建立和清單 | `create_session` 帶 `RequestKey`；`list_sessions` 分頁；`watch_sessions` 訂閱變更 | 建議 |
| Session 的模型 | `SessionOpts.model` 和 `set_model`，優先於 agent 定義的模型 | 建議 |
| Session 的標題 | 第一則 `UserMessage` 的開頭；第一版不能改名和刪除，步驟 6 起可以 | 建議 |
| 子 session 的範圍 | 屬於開出它的那個 turn；父 turn 結束後不能再 `prompt` | 建議 |
| Agent 定義不在時的 `prompt` | 回傳 `AgentUnavailable`，不寫事件 | 建議 |
| 推理區塊的重用 | Provider、模型、認證方式都相同才送回 | 建議 |
| Zen 上的 Gemini | 第一版走 `llm-openai-chat`，靠 gateway 轉換；不行就不支援 | 建議 |

登入：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| 登入時送出的 host id | 憑證最後存放的那台機器的，用 `AuthService::host_id` 取得 | 建議 |
| 把 token 交給 `llm-core` | Local contract `Credentials`，由 `auth-siwc` 提供 | 建議 |
| 多筆憑證記錄 | 鍵是 `client_id` 加 `sub`；每個 provider 記一筆使用中的；較舊的匯入被拒絕 | 建議 |
| 登出 | 先向 OpenAI 撤銷，再刪掉本機的 token | 建議 |
| 方案額度的請求 | 照 OpenAI 的 preview limitations 調整；用量上限不重試 | 建議 |

Remote 和 UI：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| 訂閱串流的內容 | Durable、live、快照、重置四種 | 建議 |
| 連線狀態 | `rpc-client` 發出通知事件 `remote.link` | 建議 |
| 沒有匯出的 Service | 握手時回報匯出清單；呼叫回傳 `not_exported` | 建議 |
| gpui 的主執行緒 | App 迴圈由 `mh-cli` 啟動並活到 process 結束；`ui-shell` 只管視窗 | 建議 |
| View 的註冊 | `ui-native-api` 裡的 `ViewHost`；`UiShell` 接受 Command、StatusItem 和 Panel，由視窗決定位置 | 已實作 |
| Slot | 第一版固定六個，插件不能宣告 | 建議 |
| 快捷鍵衝突 | 插件名稱排前面的生效 | 建議 |

設定、JS 和里程碑：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| Profile 的覆寫 | 有 `extends` 就疊在內建的上面；沒有就是完整的 profile | 建議 |
| 命令列的核准 | `cli-run` 在 TTY 上問 y/n；不是 TTY 就拒絕 | 建議 |
| JS 插件的全域功能 | `console`、計時器、`fetch`，以及 `js-host` 提供的 `mh` 模組；檔案和 process 透過 tool 呼叫 | 建議 |
| JS 插件的信任 | 當成受信任的程式碼；上限是為了穩定 | 建議 |
| 釘住版號的套件 | gpui、GPUI Kit、oxc；跟 `flake.lock` 一起升級 | 建議 |
| 步驟 2 的切法 | 分成 2a 最小路徑和 2b 補齊；`mh-profile`、`mh-cli`、`tools-core` 在 2a | 建議 |
| 開工前的實驗 | gpui 加 tokio、QuickJS 的上限在步驟 1 之前，已經做完；SQLite、路徑限制、profile、HTTP 四個在步驟 2a 之前，已經做完；Responses 的真實串流在寫 `contracts/llm` 之前；SIWC 在步驟 2b 一開始 | 建議 |

## 2026-12-29 的實驗之後

[開工前的兩個實驗](milestones.md#開工前的實驗)做完之後加進 spec 的選擇，全部還沒確認。

GUI：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| gpui 的結束方式 | `QuitMode::Explicit`；`Runtime::shutdown` 回傳之後 `mh-cli` 才要求 gpui 結束，結束前要做的事不放在啟動函式回傳之後 | 建議 |
| gpui 連顯示伺服器的時間點 | 以 headless 啟動；`ui-shell` 的 `apply` 才連上去，連不上就回傳錯誤；撤銷時切回 headless | 建議 |
| 顯示伺服器連不上時的命令列 | `mh --profile <name>` 直接失敗並印出原因 | 建議 |
| App 迴圈結束後的 `UiThread` | 回傳錯誤，靠 `ui-native-api` 自己立的旗標 | 建議 |
| View 的釋放 | `ViewHost` 的撤銷先等 view 的釋放通知，再等主執行緒跑完一件空的工作 | 建議 |
| gpui 的平台後端 | `gpui_platform` 跟 gpui 釘同一個版號，只有 `ui-native-api` 依賴它 | 建議 |

JS：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| JS 的 CPU 時限 | Interrupt handler 之外加 host 的 watchdog；超過時限再加寬限時間就中止，不等執行緒 | 建議 |
| JS 的記憶體上限 | 自己計數的 allocator，超過時通知 host；不只設 QuickJS 的上限 | 建議 |
| JS 插件的中止 | 由 host 單方面決定；旗標立起來之後不再執行那個插件的 JS，也不收它的訊息 | 建議 |
| 還沒結束的 JS 執行緒 | Effect 等一小段時間就放手；執行緒上不放屬於 scope 的東西；`ptc-quickjs` 限制同時有幾條 | 建議 |
| QuickJS 問 interrupt handler 的間隔 | 用原本的 10000，不改 `rquickjs-sys`。改成 100 的效果量過了，留作之後的選項 | 建議 |

## 2026-12-30 做完步驟 1 之後

[步驟 1](milestones.md#1-runtime-核心) 實作時定下來的選擇。Spec 原本把這些簽名標成草案，或是沒有寫到。

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| 錯誤型別 | `apply` 和 handler 回傳 `anyhow::Result`；核心的方法回傳 `mh_core::Error` | 已定案 |
| `effect` 的參數 | 一個 future，不是 closure | 已定案 |
| Scope 結束後的 `emit` | 通知事件不送；攔截事件回傳 `Rejected`，原因是 `Disposed`，`by` 是發送者。原本寫每個方法都回傳錯誤 | 已定案 |
| Handler 的寫法 | 維持 `ctx.on::<E>(handler)`；closure 要自己標參數的型別 | 已定案 |
| 時限的設定 | `Runtime::with_limits(Limits)`；`Runtime::new` 用建議值 | 已定案 |
| `child` 的回傳值 | `Result<Context>`，因為還活著的子 scope 名稱不能重複 | 已定案 |
| `start` 和 `enable` 的回傳值 | 不回報 `apply` 的失敗；插件落到 Failed 仍然回傳 `Ok`，host 看 `status` | 已定案 |
| `disable` 的回傳值 | 插件沒有乾淨結束時回傳錯誤 | 已定案 |
| CI 的依賴規則 | 比原本多四條：`mh-core` 不依賴 workspace 裡的任何其他 crate；`crates/` 底下只有 `mh-cli` 能依賴插件；contract 在 `crates/` 底下只能依賴 `mh-core`；沒登記的 contract 目錄會失敗 | 已定案 |

## 2026-12-30 步驟 2 之前的實驗之後

[步驟 2a 之前的四個實驗](milestones.md#開工前的實驗)做完之後加進 spec 的選擇，全部還沒確認。

Session 和鎖：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| SQLite 的綁定和設定 | rusqlite 的 `bundled`；WAL 加 `synchronous=FULL`，macOS 上再加 `fullfsync` | 建議 |
| `SessionStore` 的寫入 | Async，一次一批，一批一個交易；由一條專用的執行緒寫；呼叫者被取消時不撤回 | 建議 |
| 訂閱怎麼接上 | `SessionStore` 照 commit 的順序發出通知；訂閱者先接通知再讀資料庫，通知滿了就從資料庫補讀 | 建議 |
| 資料目錄的鎖的做法 | 一個獨立的鎖檔加 `flock`，檔案裡寫 pid；拿不到鎖的一方等一下再讀 pid；不用 SQLite 的 exclusive 模式 | 建議 |

`tool-fs`：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| 打開檔案的方式 | 解析、比對，再用路上不准有 symlink 的方式打開，Linux 上是 `openat2`，macOS 上是 `O_NOFOLLOW_ANY`；不用 cap-std | 建議 |
| mh 自己的目錄 | `tool-fs` 啟動時先建好四個目錄再解析 | 建議 |
| 檔案的種類 | 只收一般檔案；型別從開好的檔案讀 | 建議 |
| `cwd` 的解析 | Session 建立時解析一次，之後都用解析過的 | 建議 |
| Hardlink | 擋不住，寫進文件，不處理 | 建議 |

Profile：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| 插件拿到的設定 | `mh-profile` 的 `PluginConfig`，不是 `toml::Table`；錯誤帶檔案、行和欄 | 建議 |
| 不認識的欄位怎麼把關 | 設定型別的每個 struct 寫 `deny_unknown_fields`，不用 `flatten`；`mh-profile` 提供一個測試，有設定的插件都要跑 | 建議 |
| 疊加的細節 | Table 逐欄位合併，array 整個換掉；`extends` 不能跟 `plugins` 並用；`remove` 一個不在清單裡的插件、替沒啟用的插件寫區塊，都是錯誤 | 建議 |

LLM：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| HTTP client | reqwest 和它預設的 rustls；SSE 用 eventsource-stream | 建議 |
| 模型呼叫的逾時 | 不設整個請求的時限；設連線的時限和兩次讀取之間的時限 | 建議 |
| 模型呼叫的取消 | 丟掉 response | 建議 |
| 錯誤 body 的解析 | 找得到 `error.message` 就用，找不到就用整段文字 | 建議 |
| 很長的 `retry-after` | 超過一個上限就不重試，turn 以失敗結束 | 建議 |
| Provider 的 base URL | 每種協定一個，不是每個 provider 一個 | 建議 |
| Gateway 的模型表 | Zen 和 Go 的模型、協定、base URL 和 context 上限從它們的模型清單取得，不內建 | 建議 |
| 推理區塊什麼時候送回去 | Provider、模型和認證方式都相同才送；同一個 provider 的 Claude 模型之間全部照送 | 建議 |
| Claude 的推理失效時 | 加上 `drop_block` 重送一次，這個 session 之後都帶著 | 建議 |
| Chat Completions 的推理欄位 | 照收到的欄位存和送，不照模型決定 | 建議 |
| `context.build` 能改什麼 | 什麼都能改，但規定加在尾端；改前面的代價寫進文件 | 建議 |
| Session 中途 tool 清單改變 | 照常生效，接受之前的推理失效 | 建議 |

`retry-after` 的上限還沒有依據，因為沒有遇過真的 429。

## 2026-12-30 做完步驟 2a 之後

實作時定下來、或跟原本的 spec 不同的地方。

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| `Llm::call` 的形狀 | 文字送進呼叫者給的 sink，回傳值是整則回覆；不回傳 `Stream` | 建議 |
| 沒有指定模型 | `SessionInfo.model` 是 `None`，`prompt` 回傳 `NoModel`。內建的 profile 沒有預設模型 | 建議 |
| 訂閱的快照 | 沒有進行中的回覆時也送，內容是 `None`，client 才知道已經追上 | 建議 |
| `ChildSessionEnded` 什麼時候寫 | 父 turn 結束時，每個子 session 一筆；從來沒有 `prompt` 過的記成 `Unused` | 建議 |
| 等核准時 turn 結束 | `Approvals::request` 回傳錯誤，不當成使用者拒絕 | 建議 |
| 結束的順序 | `mh-cli` 先停用 `agent-default` 再 `shutdown`。協定和 tool 的插件不提供 Service，runtime 不知道要讓它們等 agent，進行中的 turn 會變成失敗而不是取消 | 建議 |
| `tool-fs` 的 tool | `read_file`、`list_dir`、`write_file`、`edit_file`；`edit_file` 要換掉的文字必須剛好出現一次 | 建議 |
| API key 的檔案 | 設定目錄下的 `keys/<provider>`，一個檔案一把 key | 建議 |
| 用量的金額 | 還沒算，`cost` 是 `None`；步驟 6 起用模型清單的價格算 | 建議 |
| 內建的 `desktop` | 只列已經做好的插件；`anthropic` 等 `llm-anthropic-messages` 做好再加 | 建議 |

## 2026-12-30 做完步驟 2b 之後

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| 協定插件共用的程式 | `crates/llm-http`：HTTP、SSE、錯誤分類。協定插件自己加 key 的 header | 建議 |
| 檔案鎖 | 從 `session-sqlite` 搬到 `crates/data-lock`，`auth-siwc` 也用它 | 建議 |
| 插件怎麼知道自己要停 | `mh-core` 加 `ctx.stop_token()`，在依賴它的插件 dispose 之前觸發 | 建議 |
| Provider 撤銷 token | `Credentials` 多一個 `revoked`，帶著被拒絕的 token，所以晚到的回應不會清掉新的 token | 建議 |
| 內建 profile 的 `openai` | 維持 API key。登入之後使用者自己在 profile 加 `openai = "siwc"` | 建議 |
| `mh auth logout` 和 `status` | 沒有這兩個命令；`AuthService` 已經有對應的方法 | 未定 |
| `mh auth push` | 等步驟 3 的 `rpc-client`。已經做好 | 決定 |
| `shell` 的環境變數 | 跟 mh 的一樣，包括放在環境變數裡的 API key。每次呼叫都要使用者核准 | 未定 |

## 2026-12-30 做完步驟 3 之後

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| WebSocket 函式庫 | tokio-tungstenite 0.30，不開 TLS | 建議 |
| 兩端共用的程式 | `crates/rpc-protocol`：訊息、每個方法的參數和回傳型別、錯誤的轉換、token 檔案 | 建議 |
| 太慢的 client | Server 等網路有空再要新的事件，不用 `lagged` 結束訂閱 | 建議，改了原本的規格 |
| `not_exported` 的型別 | `AgentError` 和 `AuthError` 各多一個 `NotExported` | 建議 |
| 協定版本 | 一個字串，兩邊要完全相同，現在是 `1` | 建議 |
| 連線的 token | Server 第一次啟動時自動產生 | 建議 |
| 遠端的 `mh run` 被中斷 | 取消 server 上的 turn | 建議 |
| 遠端 session 的工作目錄 | Server 的預設工作目錄；`mh run` 沒有參數可以指定別的 | 未定 |
| `remote.link` 目前的狀態 | 通知事件 `remote.watch` 帶著一個 channel，`rpc-client` 回一個 `watch::Receiver`，見[連線狀態](remote.md#連線狀態) | 建議 |

## 步驟 4 的實作

寫 GUI 時加進 spec 的選擇，全部還沒確認：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| Slot 的型別 | Enum，不是字串，寫錯名稱編不過 | 建議 |
| `on_action` 的結果 | 給使用者看的文字，或失敗的原因；`invoke` 也回傳它 | 建議 |
| `UiFeed::subscribe` 的內容 | 每次送整份清單，不送差異 | 建議 |
| 正在看的 session | `UiShell` 記住並讓插件訂閱 | 建議 |
| `ui-shell` 自己的快捷鍵 | `secondary-shift-p` 是 Command 清單，`secondary-q` 是結束 | 建議 |
| 回覆裡的遠端圖片 | 不下載 | 建議 |
| CI 的除錯資訊 | 只留行號，不然同時連結好幾個含 gpui 的測試時記憶體不夠 | 建議 |

## 2026-12-30 做完步驟 5 之後

寫 JS 插件時加進 spec 的選擇，全部還沒確認：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| QuickJS 的上限放在哪裡 | `crates/js-engine`，`js-host` 和 `ptc-quickjs` 共用 | 建議 |
| 轉譯後的 TS | 不快取。量過了，500 行用不到 1 毫秒；原本寫的是存在 cache 目錄 | 建議 |
| JS 插件的入口 | 目錄裡的 `index.ts` 或 `index.js` | 建議 |
| `ctx` 上的 primitive | `require`、`on`、`effect`、`spawn`；原本寫的是 `provide` 以外全部 | 建議 |
| JS handler 沒改到的部分 | 用 Rust 這邊原本的值，不用 JSON 來回之後的 | 建議 |
| JS 這邊的欄位名稱 | camelCase，參數叫 `args`；`context.build` 的訊息保持 log 的格式 | 建議 |
| JS 插件第一次載入的順序 | 照目錄名稱一個一個來 | 建議 |
| `ctx.effect` 的時限 | 每個 1 秒；插件被中止時不跑 | 建議 |
| `fetch` 回應的上限 | 16 MB，只有文字 | 建議 |
| Tool 參數層數的檢查 | 從 agent loop 移到 `tools-core`，巢狀的呼叫也檢查 | 建議 |

## 五個步驟之後

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| Daemon 由誰管 | launchd 和 systemd 的 user service，不自己脫離終端機 | 已定案 |
| 本機的視窗用不用 daemon | 使用者自己選；直接執行 `mh` 的行為不變 | 已定案 |
| `cwd` 開頭的 `~` | 由 agent 這一端展開 | 建議 |
| Daemon 的預設工作目錄 | 沒有，每個 session 自己選。不退回家目錄，因為 `tool-fs` 讀那裡的檔案不用核准 | 已定案 |
| 挑工作目錄的方法 | `AgentService::list_directories`，由 agent 列出它那台機器的目錄 | 建議 |
| `mh daemon` 帶進服務的環境變數 | 固定的幾個，不含 API key | 建議 |

## 2026-12-30 重新設計 GUI 之後

五個步驟做完之後，拿視窗跟主流的 coding agent 桌面 app 對照，把差距排成[步驟 6 到 8](milestones.md#6-視窗和對話)。對照的對象列在 [references.md](references.md)，畫面的 mockup 見 [ui.md](ui.md#視窗的版面)。

下面這張表確認過了。其中兩列改掉了最上面那張表的選擇，改之前的內容在 git 歷史裡。

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| GUI 的標準 | 至少對齊主流的 coding agent 桌面 app | 已定案 |
| 範圍 | 步驟 6 是視窗和對話，大多只動 UI 插件；步驟 7 是檔案、git 和終端機的 contract；步驟 8 是 agent 的能力 | 已定案 |
| 遠端邊界 | 步驟 7 加兩個可遠端的 contract：`WorkspaceService` 和 `TerminalService`。原本是只開三條，而且不做遠端的檔案和終端機 | 已定案 |
| 核准的模式和規則 | 仍然是插件，但內建：模式和記住的規則由 `approval-default` 判斷，`Answer` 多帶範圍和拒絕的說明。原本是 auto mode 由使用者自己的插件提供 | 已定案 |
| Review 的資料來源 | 以 git 為主，不靠 `tool-fs` 在寫入前自己留的快照，因為 `shell` 改的檔案那樣抓不到 | 已定案 |
| 一個視窗多台機器 | 一次看一台，在視窗裡切換；contract 不改 | 已定案 |
| 主流有、但先不做的 | 內建瀏覽器、排程、分割檢視和多視窗、語音、手機遙控、PR 和 CI 的整合 | 已定案；手機遙控[後來另排計畫](#2027-01-01-手機遙控) |

其餘是把上面的選擇寫進 spec 時加的，全部還沒確認。

步驟 6，視窗和對話：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| Slot | 多一個 `settings`，放設定頁；`add_view` 多帶標題和圖示，分頁不再顯示插件名稱 | 建議 |
| 視窗自己的設定和狀態 | 設定在設定目錄的 `window.toml`，狀態在 state 目錄的 `window.json`；都在 client 這一端 | 建議 |
| 預設的模型、強度和模式 | 視窗記住上次選的，開新 session 時明確帶上；不寫回 agent 那一端的 profile | 建議 |
| 改 agent 那一端的設定 | 不做通用的設定寫回。視窗能改的只有 API key 和記住的規則，各有自己的呼叫；其餘還是改 profile 再重啟 | 建議 |
| Session 的改名、封存、刪除 | `rename_session`、`set_archived`、`delete_session`；前兩個寫事件，刪除把整份 log 拿掉 | 建議 |
| 未讀 | Client 自己記每個 session 看到哪裡，不進 log | 建議 |
| 排隊和插話 | 佇列在 agent 這一端，存在 log 裡；`prompt` 多一個參數，說 session 正在忙的時候怎麼辦 | 建議 |
| Turn 取消或失敗時的佇列 | 排著的全部退回，不自動開下一個 turn | 建議 |
| 模式 | `Ask`、`AcceptEdits`、`Full` 三種；是 session 的狀態，寫進 log，turn 進行中也能改 | 建議 |
| 記住的規則 | Tool 的名稱，`shell` 另外可以有命令的開頭；範圍是這個 session 或這個目錄 | 建議 |
| 規則存在哪裡 | `agent-default` 保存，帶在 `tool.before` 上；怎麼判斷留給核准插件 | 建議 |
| `shell` 規則的比對 | 命令裡有 shell 的控制字元就不比對，照常詢問 | 建議 |
| 副作用的種類 | `ToolDef` 的 `side_effect` 從 bool 改成三種：沒有、只改 `cwd` 底下的檔案、其他 | 建議 |
| 推理強度 | Session 的選項，跟模型一起改；可選的等級從模型清單來 | 建議 |
| 推理的顯示 | 協定插件另外交出一份看得懂的摘要；UI 不解讀原本的推理區塊 | 建議 |
| API key 的管理 | `AgentService` 的 `list_providers` 和 `set_api_key`；預設只收 loopback 來的 | 建議 |
| 系統通知 | `UiShell::alert`；視窗不在前景，或那個 session 不在畫面上才發 | 建議 |
| macOS 的系統通知 | gpui 的，走 `UNUserNotificationCenter`；沒有打包時退回視窗裡的通知。原本借 Terminal 的名義發 | 建議 |
| macOS 的 app | 自己的腳本建 `mh.app`，不用 `cargo-bundle`；從 Finder 打開時用 login shell 的環境變數 | 建議 |
| 遠端協定的版本 | 改成 `2`，因為 `prompt` 和 `respond` 的參數變了 | 建議 |

步驟 7，工作區和終端機：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| Contract 的切法 | 檔案和 git 合成 `WorkspaceService`，終端機是 `TerminalService` | 建議 |
| 路徑的範圍 | 跟 `tool-fs` 一樣限制在 session 的 `cwd` 底下；檢查的程式搬到共用的 `crates/fs-confine` | 建議 |
| git 的用法 | 呼叫那台機器上的 `git`，不連結函式庫 | 建議 |
| 每個 turn 的快照 | 存在 mh 資料目錄裡的另一個 git 目錄，不動使用者的 `.git`；turn 裡第一個有副作用的呼叫之前才做 | 建議 |
| Worktree 的位置 | `$XDG_DATA_HOME/mh-worktrees/`，在 mh 自己的四個目錄之外，所以 `tool-fs` 不用開例外 | 建議 |
| 清單的分組 | `SessionOpts` 多一個 `project`；worktree 的 session 歸在原本的 repo 底下 | 建議 |
| 終端機的串流 | 輸出沒有 `seq`；重新訂閱時先送一份畫面的快照 | 建議 |
| 終端機的元件 | `alacritty_terminal` 解析，自己用 gpui 畫；PTY 用 `portable-pty` | 建議 |
| 切換機器 | `rpc-client` 用 `remote.connections` 事件交出 local 的 `Connections`；清單存在 client。`desktop` 的 agent 在同一個 process，沒有切換 | 建議 |
| RPC 的巨集 | 第四個可遠端的 contract 出現了。寫成 `rpc-protocol` 裡的宣告式巨集 `remote_service!`，不是 proc macro，見 [contracts.md](contracts.md#rpc-的巨集) | 做了，跟原本的建議不同 |
| 內建的 `server` 匯出什麼 | 兩個新的都列。能連上的人本來就能叫 agent 跑命令再自己核准，所以終端機沒有多給權限 | 建議 |

步驟 8，agent 的能力：

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| 圖片 | `UserInput` 多帶圖片，存在 log 裡；只收圖片，不收其他種類的檔案 | 建議 |
| `@` 檔案 | 只是文字裡的路徑，模型自己用 tool 讀；contract 不用改 | 建議 |
| 問使用者 | Local contract `Questions`，形狀跟 `Approvals` 一樣；`ask_user` 由 `tool-ask` 提供 | 建議 |
| 計畫模式 | 第四種模式 `Plan`，不是另一個 agent 定義，所以同一個 session 可以從計畫接著做 | 建議 |
| 子 agent | `tool-task` 的 `task`；同一則回覆裡的 `task` 同時執行，其他 tool 維持依序 | 建議 |
| 指示檔 | `agent-instructions` 監聽 `context.build`，把 `AGENTS.md` 放在訊息的最前面 | 建議 |
| 壓縮 | `Compacted` 帶摘要；log 不刪，只改送給模型的範圍 | 建議 |
| Fork | 把分叉點之前的事件複製到新的 session | 建議 |
| 改掉之前的訊息 | 一律是 fork，不截斷 log | 建議 |
| 還原檔案 | 用步驟 7 的快照；還原之前先記一個快照，所以還原本身可以復原 | 建議 |
| 搜尋內容 | `session-sqlite` 的全文索引，`AgentService::search` | 建議 |
| 標題 | 第一個 turn 結束後由 `small_model` 產生；改過名的不動 | 建議 |
| 搜尋的 tool | `tool-fs` 加 `grep` 和 `glob` | 建議 |

對照時看到、但沒有排進這三步的：MCP、web fetch、`shell` 的 sandbox、agent 留在背景的命令、釘選、把好幾台機器的 session 列在同一個清單。它們在[之後](milestones.md#之後)。

## 2026-12-31 照 mockup 重做外觀之後

結果在[視窗的外觀](milestones.md#視窗的外觀)。下面是做的時候選的，全部還沒確認。

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| 共用的外觀放哪裡 | `ui-native-api` 的 `look`。插件不能互相依賴，而它們都已經依賴這個 crate | 建議 |
| 顏色和長度的來源 | Mockup。元件庫的主題換成自己的兩份，不用它預設的 | 建議 |
| 新 session 的右側欄 | 不顯示，標題列的開關也不顯示，因為還沒有檔案和修改 | 建議 |
| 記住規則的按鈕 | 按下去的範圍是這個 session，旁邊的箭頭才選目錄。原本是先選範圍再按 | 建議 |
| 新 session 的模型在兩個地方改 | 透過 `UiShell` 的 `model`，由 `ui-chat` 保存。`contracts/ui` 不認識 agent 的型別，所以裡面是名稱 | 建議 |
| 不用元件庫的動畫和焦點的光暈 | 圓環用自己的時鐘，焦點只換邊框的顏色 | 建議 |

## 2026-12-31 輸入框的指令清單之後

結果在[指令清單](milestones.md#指令清單)。下面是做的時候選的，全部還沒確認。

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| 輸入框怎麼拿到 Command | `UiShell` 多 `commands()` 和 `run_command(id)`。`ui-shell` 給同一份合併的清單，執行也由它做，跟 Command 清單點一下走同一條路 | 建議 |
| 清單顯示在哪 | 輸入框上面，跟 `@` 的檔案清單一樣，不用置中的 Command 清單 | 建議 |
| 比對 | 每個詞都要在標題或 Command 的名稱裡，不管大小寫和順序。空白的查詢列出全部 | 建議 |
| 一次列幾個 | 8 個，和 `@` 一樣。其他的寫在最後一行 | 建議 |
| 上下鍵和 Esc | 上下鍵在清單裡移動，繞回開頭；Esc 把清單和文字一起收掉。Enter 執行 | 建議 |
| 執行或收起之後的文字 | 整段拿掉。打 `/` 的時候輸入框裡除了 Command 沒有別的東西 | 建議 |

## 2027-01-01 手機遙控

[重新設計 GUI](#2026-12-30-重新設計-gui-之後)時列為「先不做」的手機遙控改排為獨立計畫。規格在 [remote-control.md](remote-control.md)，RC1～RC3 已實作，使用者回報實測可用。

| 項目 | 目前的選擇 | 狀態 |
| --- | --- | --- |
| 第一版 | 接手電腦上的任務、從手機開新任務。RC1 到 RC3 都走通才算完成 | 已定案 |
| 誰執行 turn | 常駐 daemon。桌面用 `--profile remote`，兩端共用同一個 `AgentService`，不搬移 session | 已定案 |
| 手機介面 | 先做手機網頁，之後加 PWA。先不做原生 app | 已定案 |
| 怎麼連 | 使用者自己的 VPN、HTTPS、個別裝置配對。預設關閉，不架公網中繼 | 已定案 |
| Web 和桌面 RPC | `remote-web` 用 HTTP JSON 和 SSE，只開手機需要的操作。既有 RPC 和 token 不交給瀏覽器 | 已定案 |
| 路由與配對 | `/api/v1`；`mh remote pair` 後由電腦 `confirm`，`devices` 和 `revoke` 管理授權 | 已實作 |
| 通知管道 | RC5 再評估 | 建議 |

## 未決問題

原本列的四個問題都有了建議的答案，在上面的表裡：

| 問題 | 答案在哪一列 |
| --- | --- |
| `mh-profile`、`mh-cli`、`tools-core` 排進哪一步 | 步驟 2 的切法 |
| 命令列怎麼回答核准請求 | 命令列的核准 |
| Agent 定義被卸載後再 `prompt` 會怎樣 | Agent 定義不在時的 `prompt` |
| JS 的 key 和 contract 目錄名對不上 | Service 的字串名稱 |

還要實測才知道的事：

- 搬到另一台機器的 SIWC 憑證在那裡真的 refresh 一次。搬過去之後能送出請求，這件事[測過了](milestones.md#3-remote)。
- [Zen 上的 Gemini](llm-auth.md#llm-provider) 能不能走 Chat Completions。在 Go 上可以，Zen 還沒測。
- 用 OpenAI 的 API key 的 Responses 串流。OpenCode Go 和方案額度都[測過](milestones.md#responses-的真實串流的結果)了，這一種還沒有。
- 直接連 Anthropic 和直接連 Chat Completions 的廠商。兩種協定都[只透過 OpenCode Go 測過](milestones.md#chat-completions-和-messages-的真實串流的結果)。
- 較新的 Claude 模型在歷史被改過時真的會回 400 嗎，以及在 Claude 模型之間切換時推理區塊全部照送會怎樣。目前只看過文件。
- 兩種協定在串流中途的錯誤事件。
- [事件 log](milestones.md#sqlite-的事件-log-和檔案鎖的結果) 在斷電之後的狀態。實驗只 kill 了 process。

「OpenCode Go 每個模型走哪種協定」已經有答案，在[模型清單](milestones.md#gateway-的模型清單)裡。

步驟 6 到 8 還沒有答案的事：

- 模型清單的 `capabilities.effort_updates` 是 `false` 時，對話中途改強度會怎樣。
- 直接連 OpenAI 和 Anthropic 時，推理強度的等級和價格從哪裡來。兩個 gateway 的清單有，這兩家沒有清單可讀。
- `Full` 模式下 `shell` 不再詢問，而它的環境變數裡可能有 API key。上面「`shell` 的環境變數」那一列還是未定。
- 同一台機器上開兩個視窗時，`window.toml` 和 `window.json` 是後寫的贏。夠不夠用還不知道。
- 其餘的未知排成了[實驗](milestones.md#開工前的實驗)：系統通知、推理的強度和摘要、終端機的元件、影子 git 目錄的快照、圖片輸入。

## 建議值

散在各檔的數字都還沒確認，集中列在這裡。遠端訊息的上限在 review 之前是 1 MB，其餘沿用原本的數字或是新加的。

| 數值 | 建議值 | 出處 |
| --- | --- | --- |
| Dispose 的時限 | 5 秒 | [Dispose 的順序](runtime-core.md#dispose-的順序) |
| 超時後每個 effect 的時限 | 1 秒 | [Dispose 的順序](runtime-core.md#dispose-的順序) |
| Task 的寬限時間 | 1 秒 | [Task 的取消](runtime-core.md#task-的取消) |
| 通知事件 handler 的預設時限 | 5 秒 | [事件](runtime-core.md#事件) |
| `approval-default` 的優先權 | 1000 | [Tool 核准](agent.md#tool-核准) |
| Tool 輸出的上限 | 64 KB | [預設的 agent loop](agent.md#預設的-agent-loop) |
| `list_sessions` 一頁的筆數 | 200 | [呼叫語意](agent.md#呼叫語意) |
| Session 標題的長度 | 60 個字 | [AgentService](agent.md#agentservice) |
| 模型呼叫的重試次數 | 3 次 | [LLM provider](llm-auth.md#llm-provider) |
| Tool 參數的層數上限 | 64 | [預設的 agent loop](agent.md#預設的-agent-loop) |
| 會等的 `retry-after` 上限 | 60 秒 | [LLM provider](llm-auth.md#llm-provider) |
| `TurnEnded` 寫不進去時多久重試 | 5 秒 | [Log 的不變式](agent.md#log-的不變式) |
| 模型呼叫的連線時限 | 10 秒 | [LLM provider](llm-auth.md#llm-provider) |
| 模型呼叫兩次讀取之間的時限 | 120 秒 | [LLM provider](llm-auth.md#llm-provider) |
| 遠端單一訊息的上限 | 16 MB | [訊息格式](remote.md#訊息格式) |
| 遠端請求的時限 | 90 秒 | [失敗語意](remote.md#失敗語意) |
| Ping 的間隔，和當成斷線的沉默時間 | 10 秒，30 秒 | [連線](remote.md#連線) |
| 重連的間隔 | 0.5 秒開始加倍，最多 15 秒 | [連線](remote.md#連線) |
| `prompt` 輸入的上限 | 4 MB | [呼叫語意](agent.md#呼叫語意) |
| RPC 的埠號 | 7400 | [profiles.md](profiles.md) |
| 拿不到鎖時等多久再讀 pid | 20 毫秒 | [檔案位置](profiles.md#檔案位置) |
| JS 插件的記憶體上限 | 64 MB | [profiles.md](profiles.md) |
| JS 同步執行的時限 | 1 秒 | [profiles.md](profiles.md) |
| JS 等一個 Promise 的時限 | 30 秒 | [profiles.md](profiles.md) |
| JS 超過 CPU 時限後的寬限時間 | 0.3 秒 | [上限怎麼把關](plugins.md#上限怎麼把關) |
| 等 JS 執行緒結束的時間 | 0.3 秒 | [上限怎麼把關](plugins.md#上限怎麼把關) |
| JS 執行緒的堆疊 | 8 MiB，QuickJS 的堆疊上限 1 MiB | [上限怎麼把關](plugins.md#上限怎麼把關) |
| `ptc-quickjs` 的五個上限 | 見表 | [Programmatic tool calling](plugins.md#programmatic-tool-calling) |
| `ptc-quickjs` 還沒結束的執行緒 | 最多 4 條 | [Programmatic tool calling](plugins.md#programmatic-tool-calling) |
| 對話捲動和串流的 frame time | 第 95 百分位 16 毫秒 | [GUI 框架：gpui](ui.md#gui-框架gpui) |
| 側欄和面板的大小 | 左 264、右 440、底部 280 像素；可以拖到 200 到 640 | [視窗的版面](ui.md#視窗的版面) |
| 佇列的長度 | 最多 32 則 | [排隊和插話](agent.md#排隊和插話) |
| 改名的長度 | 最多 200 個字 | [AgentService](agent.md#agentservice) |
| `WorkspaceService` 讀一個檔案的上限 | 1 MB | [WorkspaceService](workspace.md#workspaceservice) |
| `WorkspaceService` 一次列出的項目 | 2000 個 | [WorkspaceService](workspace.md#workspaceservice) |
| `@` 找檔案的結果 | 最多 50 個 | [WorkspaceService](workspace.md#workspaceservice) |
| 終端機留下的輸出 | 10,000 行 | [TerminalService](workspace.md#terminalservice) |
| 自動壓縮的門檻 | Context 上限的 80% | [壓縮](agent.md#壓縮) |
| 搜尋內容的結果 | 一頁 50 筆 | [搜尋](agent.md#搜尋) |
