# 增強 agent 的執行能力（提案）

接在[里程碑](milestones.md)的步驟 8 和網頁搜尋之後。以下是建議順序。A1 到 A3 在 2026-12-31 做完，結果見[里程碑](milestones.md#背景命令-a1-到-a3)；B 的本機 stdio 版已實作，C、D 還沒實作。每一段都能單獨交付，預設不替現有 profile 增加執行權限。

第一個要跑通的例子：使用者請 agent 開一個開發伺服器、修一個錯誤、跑測試。Agent 不必等伺服器退出就能繼續；下一個 turn 能查同一份輸出，使用者在 agent 閒置時也能停掉它。這不是讓 agent 自動排程或在使用者離開後一直呼叫模型。

## A. 可管理的背景命令

目前 `plugins/tool-shell` 的 `shell` 等命令結束，逾時或取消會清掉 process group。保留這條路，不把 `&` 或逾時自動解讀成背景執行。先只支援非互動命令，不接管使用者的 PTY。

### A1. 先驗證生命週期

在 `plugins/tool-shell/src/command.rs` 旁加測試，驗證 Linux 和 macOS 上的啟動、同組子程序、輸出塞滿管線、取消和等待退出。特別測「已啟動、還沒回傳 id 就取消」和「自然退出同時收到停止」。另測 `workspace-direnv` 和 `ShellLaunch`，確認前景與背景用同一個 cwd、啟動方式和核准過的命令。

先記錄 runtime 被強制殺掉、子程序自己離開 process group 時有哪些限制。不能保證回收的情形要寫給使用者看。

### A2. 本機執行和工具

- 在 `contracts/tools` 定義本機的 job 操作，`tool-shell` 管程序。`agent-default` 和 `tools-core` 接上取消、刪除 session 和清理。不要把命令管理加進 `mh-core`。
- 新增 `shell_start(command, timeout)`、`shell_jobs()`、`shell_read(id, cursor)`、`shell_stop(id)`。啟動只回傳 job id 和狀態，不代表服務已就緒。讀取回傳下一個 cursor、截斷提示和已知的退出原因。列表是模型在壓縮後找回工作的入口。
- 以 session 和不重用的 job id 尋址，不接受 PID。所有操作在執行端核對歸屬；fork 和子 session 不繼承控制權。唯讀的 `explore` 不增加工具。
- 啟動沿用 shell 核准，明示背景執行、目錄和期限；不沿用舊的前景命令放行規則。模型要求停止也要走權限檢查。使用者可以直接停止自己的工作，不需要等模型同意。
- 狀態：啟動中 → 執行中 → 已結束。終態只寫一次，區分正常退出、非零退出、啟動失敗、停止、逾時和中斷。重複停止回傳已有狀態。啟動失敗不佔名額。
- 成功交付 id 前取消就回收；交付後由 session 持有，turn 結束或取消不停止它。刪除 session、卸載插件或正常關閉 runtime 時停止並等待回收。重啟後不靠舊 PID 接管程序；無法確認的工作標為狀態未知。短命的 `mh run` 不提供啟動工具。
- 建議初值：每 session 同時 3 個、每 runtime 12 個、預設 30 分鐘、上限 2 小時。持續排空輸出，每份只留最後 1 MiB，每次最多讀 32 KiB，已結束只留最近 10 份／session，另設 runtime 總記憶體上限。執行中也能讀，不把整份輸出寫入對話。

驗收：用測試程式開本機服務，跨兩個 turn 查詢、讀取、停止並確認連接埠釋放。另測拒絕核准、跨 session、上限競爭、輸出截斷、逾時和卸載。舊 `shell` 測試照過。

### A3. 使用者控制與遠端

`ui-tasks` 顯示命令、時間、狀態、最後幾行和停止按鈕；`ui-chat` 的工具結果能跳到該工作。把「取消本輪」和「停止背景命令」分開。完成只更新狀態，不自動開下一輪模型呼叫。

在 `contracts/remote`、`rpc-server`、`rpc-client` 加可選能力，執行端管理狀態。重新連線先取列表再依 cursor 補輸出；重試不能重複啟動。舊端不支援或 server 沒授權時不提供入口。A2 僅供測試 profile；有使用者停止入口後才開放對應 profile 選用。

驗收：斷線時命令繼續；重連看得到期間的退出結果；兩個 client 同時停止仍只有一個終態。用 GUI 測試確認 agent 閒置時也能操作。

## B. 接入 MCP 工具（P0，本機 stdio 已實作）

`tool-mcp` 是選用插件，依賴 `tools-core` 的 `ToolRegistry`。內建 profile 都沒啟用。要試用，建立 `$XDG_CONFIG_HOME/mh/local-tools.toml`（預設 `~/.config/mh/local-tools.toml`），把下例的路徑與參數換成自己審查過的程式，再執行 `mh --profile local-tools`：

```toml
[profile]
extends = "desktop"
add = ["tool-mcp"]

[[plugin.tool-mcp.servers]]
id = "notes"
command = "/opt/notes/bin/mcp-server"
args = ["--stdio"]
env = []
timeout_ms = 10000
```

**儲存並套用設定就授權啟動程式**，不必等第一次工具呼叫。`mh-profile` 核對磁碟內容、擁有者與權限；設定目錄和檔案須屬於目前使用者、不可供群組或其他人寫入、不可是符號連結。檔案須為單一連結的普通檔案；Home Manager 連結請改用另存的本機 profile。`mh-cli` 的編輯器驗證草稿不啟動程序。不要把設定目錄指向不可信的 repo；不讀專案的 MCP 設定，也不經過工作區的 direnv。

- 每個 `[[plugin.tool-mcp.servers]]` 一個程序，共 1–8 個。`id` 唯一，限 1–20 個 ASCII 英數或 `-`。`command` 必須是絕對路徑，直接執行，工作目錄 `/`。`args` 是逐項傳入的字串，不做 shell 展開。`env` 最多列 16 個環境變數名稱，只從 mh 程序複製這些變數；兩個陣列預設都空。不要傳入不可信的 `PATH`、載入器設定或不必要的金鑰。**這不是沙箱**：程式有使用者的系統權限，且同一 runtime 的 session 共用 server。
- `notes` 的 `search` 登記成 `mcp__notes__search`。只接受 ASCII 英數、`_`、`-` 的工具名，含前綴最長 64 字元，不合者跳過，不縮寫或改名。外部工具一律 `Effect::Any`、不併行，忽略 `readOnlyHint`。啟動不等於核准呼叫；沿用既有模式、規則與核准流程，沒有核准者就拒絕。`explore` 不增加工具，`creative` 和暫存 JS 插件不能藉 MCP 執行命令。更換 server 時請用新 id，以免沿用相同工具名的核准規則。
- `timeout_ms` 預設 10000，範圍 1–60000；分別限制整次探索及每次呼叫（含排隊）。每行收發上限 1 MiB，每個 server 的目錄合計最多 1 MiB、32 頁、128 個工具。stderr 丟棄。正常工具錯誤和 JSON-RPC 錯誤回報給呼叫者；協定損壞、崩潰或執行中的呼叫中斷就停用該連線。其他 server 和內建工具仍可用。
- 逾時、取消或卸載時，對已送出且尚未回覆的請求盡力送 `notifications/cancelled`（不取消 `initialize`），關閉管線，依序以 TERM、KILL 清理同組程序並等待直接子程序退出。強制殺掉 mh 或子程序自行離組時無法保證回收。**中斷不代表沒有副作用**。不自動重連或重送；已登記的名稱仍可能列出但呼叫會失敗。先核對外部狀態，再手動重載插件或重啟 mh。

### 協定與相容性測試

固定 MCP **2025-06-18**，依官方 [生命週期](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle)、[stdio 傳輸](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports)、[工具](https://modelcontextprotocol.io/specification/2025-06-18/server/tools)、[分頁](https://modelcontextprotocol.io/specification/2025-06-18/server/utilities/pagination)與[取消](https://modelcontextprotocol.io/specification/2025-06-18/basic/utilities/cancellation)。UTF-8、每行一個 JSON-RPC 2.0 訊息。`initialize` 核對版本和 `tools` 能力 → `notifications/initialized` → `tools/list` 原樣傳遞 cursor 到末頁 → `tools/call`。處理 ping，忽略通知；工具清單只在啟動時取得。傳遞物件型 `inputSchema`；呈現文字、結構化 JSON 與 `isError`，影音只留提示。不驗證完整 JSON Schema，不抓取資源、不支援 prompts、HTTP、遠端登入或其他版本。

`cargo test --locked -p mh-cli --test mcp` 使用 `/bin/sh` 和開發環境的 `jq` 啟動多個實際 stdio 程序，測兩台同名工具、核准拒絕、唯讀 agent、環境與工作目錄、分頁及重複 cursor、格式錯誤、錯誤 id、超大回覆、逾時、取消、崩潰、卸載、故障隔離與不重送。macOS arm64 上已通過這組測試、無 GUI 的同組測試與 `ci/check.sh`。未在 Linux 或第三方 server 上實測。

## C. 跨 turn 的子 agent

保留既有 `task` 等到子 turn 完成的語意。先做「下一輪追問同一個子 agent」，再做「父 turn 結束時子 agent 還在跑」。先限一層、唯讀 `explore`，不開放同時修改同一工作區。

在 `contracts/agent` 保留 `ParentTurn` 作為建立來源，另以持久化的父子 session 關係檢查續問權限，不只依賴 `tool-task` 的記憶體集合。`agent-default`、`tool-task` 和 `ui-tasks` 提供列出、續問、取得結果和停止；子 agent 忙碌時先拒絕續問。父 session 刪除時先取消未完成的工作；完成通知不自動喚醒模型。

驗收：跨 turn 續問保留先前上下文；重啟後能找回已完成的子 session，但不重跑中斷的工作。拒絕跨父 session 操作、遞迴委派與權限擴大。原本同步 `task` 的取消行為不變。

## D. 長任務的上下文

`agent-default/src/compact.rs` 已有 80% 門檻和摘要。A、C 各自交付時就要測壓縮後找得回工作；這一步再處理長任務的品質。摘要保留目標、限制、已驗證結果、待辦與工作識別；目前狀態重新查詢，不相信舊摘要裡的「還在跑」。限制重複輸出，不更動原始事件 log。

驗收：用固定回覆的測試模型觸發兩次壓縮，中間讓背景工作結束。確認下一輪能找到結果、不重複啟動、不拆開工具呼叫與結果，摘要失敗也不丟歷史。另用真實長對話人工檢查摘要品質。

## 交付方式

每段先跑相關 crate 的測試，再跑 `ci/check.sh`。變更工具、權限或 RPC 時同步更新 `agent.md`、`profiles.md`、`remote.md` 和對應 UI 說明。把實測平台、未測項目與偏離提案的地方記回 `milestones.md`。第一個 PR 只做 A1，不改預設行為。
