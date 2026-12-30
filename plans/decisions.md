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
| Session 的標題 | 第一則 `UserMessage` 的開頭；第一版不能改名和刪除 | 建議 |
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
| View 的註冊 | `ui-native-api` 裡的 `ViewHost`；`UiShell` 只收 Command 和 StatusItem，不用指定 slot | 建議 |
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
| 用量的金額 | 還沒算，`cost` 是 `None` | 建議 |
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
