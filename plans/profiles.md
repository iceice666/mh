# Profile 與設定

一個 profile 是一份 TOML：列出要啟用的插件，再給各插件自己的設定區塊。同一個 binary 用 `mh --profile <name>` 切換。

| Profile | 插件 | 用途 |
| --- | --- | --- |
| `desktop` | Agent 全套加 UI 全套 | 單機使用 |
| `server` | Agent 全套加 `rpc-server` | 跑在遠端機器上，沒有視窗 |
| `remote` | `rpc-client` 加 UI 全套 | 連到一台 server |

舊名稱 `native` 和 `native-remote` 分別指向內建的 `desktop` 和 `remote`。
`--profile` 與 `extends` 都可繼續使用舊名稱。指定名稱時，仍優先讀同名的本機 TOML。

## 在視窗裡修改

開啟 Settings → Profile，查看這次啟動使用的本機 profile、來源和檔案位置。
General 可切換插件、編輯 provider 清單、預設模型和小模型。TOML 可直接編輯完整設定。
兩個頁籤共用草稿。Save 會檢查插件與相依性，Discard 會重新讀取磁碟上的版本。
若另一個程式已改過檔案，先複製想保留的草稿，再用 Discard 載入新版。

第一次修改內建的 `desktop` 時，編輯器會以 `[profile]` 和 `extends = "desktop"`
建立本機覆寫。遠端視窗編輯的是本機的 client profile。
要改遠端的模型和工具，請在 server 主機上修改它使用的 profile。

## 使用 Home Manager

把 mh flake 當成 input，並把 `inputs` 傳給 Home Manager module。例如在 home.nix 寫入

```nix
{ inputs, ... }:
{
  imports = [ inputs.mh.homeManagerModules.default ];
  programs.mh = {
    enable = true;
    profiles = {
      desktop = {
        profile = {
          extends = "desktop";
          remove = [ "tool-web" ];
        };
        plugin.llm-core = {
          providers = [ "openai" "anthropic" ];
          default_model = "openai/example-model";
        };
      };
      remote = {
        profile.extends = "remote";
        plugin.rpc-client = {
          url = "ws://127.0.0.1:7400";
          token_file = "~/.config/mh/token";
        };
      };
    };
  };
}
```

替換範例的模型名稱。模組只管理設定，mh 程式需另行安裝。每個屬性名稱對應
`$XDG_CONFIG_HOME/mh/<名稱>.toml`。若已有同名檔案，先將設定移到 Nix，
備份原檔並移出該路徑後再執行 `home-manager switch`。設定值會進入 Nix store，
金鑰請使用環境變數或外部檔案，避免寫入 Nix。

只有受管的 profile 會顯示 Managed by Nix。其他符號連結與唯讀檔案也只供檢視。
要交還給 app 管理，從 `programs.mh.profiles` 移除該項並重新 switch。
若需要保留內容，先另存一份，switch 後再放回原路徑作為普通檔案。

## 熱載入

視窗與 daemon 會監看目前的 profile。Save、外部編輯器儲存和 Home Manager 切換後
都會重新讀取。刪除本機覆寫會回到同名內建設定。一次性命令只在啟動時讀取。

- **Applied** 表示已套用。模型請求和重試沿用送出時的設定，新請求取用新設定。
  指定模型的 session 保留選擇。若該 provider 已移除，下次呼叫會回報無法使用。
- **Pending** 表示插件變更正在等待相關工作結束。進行中的對話、排隊的輸入、背景
  shell 工作和互動終端可繼續執行。等待時再修改會採用最新版本。
- **Reloading** 表示正在增減插件或重建受影響的服務及其依賴者。
- **Restart required** 表示變更涉及視窗本身、RPC 連線或必須停止它們的依賴。
  獨立的模型更新仍可生效，其餘插件變更等重新啟動。daemon 可用 `mh daemon restart`。
- **Reload failed** 表示設定無效或套用失敗。修正磁碟上的設定即可重試。插件啟動
  失敗時會嘗試恢復原插件，若清理或回復失敗，請修正設定後重新啟動。

### 視窗與收件匣

`desktop` 和 `remote` 預設載入 `ui-inbox`，啟動時顯示 Needs You。
兩者共用 `window.toml`，版面、草稿、稍後提醒與已讀進度存到 `native-window.json`。
首次啟動時若沒有這個檔案，會讀取先前的 `window.json`。若要沿用直接開啟對話的版面，
在自訂 profile 的 `[profile]` 加入 `remove = ["ui-inbox"]`，並在 `[plugin.ui-shell]` 設定 `native = false`。

macOS 上執行 `just app` 會建置並打開 `target/mh.app`，其中包含選單列和浮動視窗使用的
`mh-island`。從選單列的 mh 選擇 Show Agent Island 可開啟浮窗。
全域快捷鍵 ⌃⌥⌘Space 在可註冊時開啟新對話輸入框。

- ⌘I 顯示 Needs You。J 和 K 切換請求，授權按鈕只處理當次呼叫。Snooze 讓請求
  暫時離開清單 15 分鐘，代理仍會等待。Snoozed 可提前取回。
- Mission Control 顯示各對話和子任務的進度、連續失敗與長時間沒有事件的提示。
  預設隱藏已讀、未釘選且成功完成超過七天的對話，可隨時展開。
  Mark done 只會從這裡隱藏已結束的工作，有新事件時會再次列出。
- While You Were Away 依各對話的事件進度列出未讀結果，第一次開啟時略過舊紀錄。
  摘要取自最近一輪的回覆與工具執行結果，無需額外呼叫模型。
- 原有的對話、檔案、Review、終端與設定仍可使用。新版預設收起右側面板。

```toml
# profiles/desktop.toml
[profile]
plugins = [
    "session-sqlite",
    "llm-core",
    "llm-openai-chat",
    "llm-openai-responses",
    "llm-anthropic-messages",
    "auth-siwc",
    "tools-core",
    "tool-fs",
    "tool-shell",
    "tool-web",
    "workspace-direnv",
    "ptc-quickjs",
    "agent-default",
    "approval-default",
    "workspace-git", # 步驟 7
    "terminal-pty",  # 步驟 7
    "contrib-core",
    "host-admin",
    "js-host",
    "ui-shell",
    "ui-inbox",
    "ui-chat",
    "ui-sessions",
    "ui-status",
    "ui-auth",
    "ui-review",   # 步驟 7
    "ui-files",    # 步驟 7
    "ui-terminal", # 步驟 7
]

[plugin.ui-shell]
native = true

[plugin.llm-core]
providers = ["openai", "anthropic", "opencode-zen", "opencode-go"]
default_model = "<provider>/<model>"

[plugin.llm-core.auth]
openai = "siwc" # 或 "api-key"

[plugin.js-host]
memory_limit_mb = 64
cpu_timeout_ms = 1000    # 同步執行
await_timeout_ms = 30000 # 等一個 Promise
```

```toml
# profiles/remote.toml
[profile]
plugins = [
    "rpc-client", "ui-shell", "ui-inbox", "ui-chat", "ui-sessions", "ui-status", "ui-auth",
    "ui-review", "ui-files", "ui-terminal", # 步驟 7
]

[plugin.ui-shell]
native = true

[plugin.rpc-client]
url = "ws://127.0.0.1:7400" # 經過 SSH tunnel 連到 server
token_file = "~/.config/mh/token"
```

```toml
# profiles/server.toml
[profile]
plugins = [
    "session-sqlite",
    "llm-core",
    "llm-openai-chat",
    "llm-openai-responses",
    "llm-anthropic-messages",
    "auth-siwc",
    "tools-core",
    "tool-fs",
    "tool-shell",
    "tool-web",
    "workspace-direnv",
    "ptc-quickjs",
    "agent-default",
    "approval-default",
    "contrib-core",
    "host-admin",
    "js-host",
    "rpc-server",
]

[plugin.rpc-server]
bind = "127.0.0.1:7400"
token_file = "~/.config/mh/token"
export = ["agent.service", "auth.service", "ui.feed"]
allow_remote_credential_import = false
```

規則：

- 啟動順序由 `requires` 決定，不由清單順序決定。
- 列出的插件找不到、或設定區塊有不認識的欄位時，啟動失敗並指出是哪一行。
- 錯誤訊息帶檔案、行和欄。疊在內建 profile 上面時，使用者檔案裡的錯指到使用者的檔案，內建 profile 裡的錯指到內建的檔案。
- 型別不對、少了必填的欄位也一樣指出位置。少了必填的欄位時指到區塊的表頭；插件沒有區塊時，指到啟用它的那一行。
- 使用者替一個沒啟用的插件寫了區塊時，啟動失敗。
- 清單裡有兩個插件提供同一個 Service 時，啟動失敗並指出是哪兩個。
- 啟動完成後仍有插件停在 Pending，`mh` 印出它在等哪個 Service。
- 插件的設定型別由插件自己定義。`mh-cli` 把對應的區塊交給插件的建構函式，核心不經手設定。
- 交給建構函式的是 `mh-profile` 的 `PluginConfig`，不是 `toml::Table`。插件用它把區塊轉成自己的型別，錯誤才帶得出位置，見[實驗](milestones.md#profile-的錯誤位置的結果)。
- 設定型別的每個 struct 都要寫 `#[serde(deny_unknown_fields)]`，而且不用 `#[serde(flatten)]`，不然不認識的欄位會被默默接受。`mh-profile` 提供一個測試來檢查這件事，有設定的插件都要跑。
- `export` 用的是 [Service 的名稱](contracts.md#service-的名稱)。

上面的埠號和數值是示意，還沒定。內建的 profile 只列已經做好的插件，所以上面沒有[步驟 8 的插件](#步驟-6-到-8-加的插件和檔案)。內建的 `server` 和 `remote` 也不寫 `token_file`，用設定目錄下的 `token`。`server` 預設只綁 `127.0.0.1`，所以 `remote` 的範例連的是 tunnel 在本機的那一端；用 Tailscale 直接連時，兩邊的位址都要改。

## 步驟 6 到 8 加的插件和檔案

插件做好之後才加進內建的 profile。步驟 7 的已經加進去了，內建的 `server` 也匯出 `workspace.service` 和 `terminal.service`；步驟 8 的還沒實作。

| 插件 | `desktop` | `server` | `remote` | 步驟 |
| --- | --- | --- | --- | --- |
| `workspace-git` | 有 | 有 | — | 7 |
| `terminal-pty` | 有 | 有 | — | 7 |
| `ui-review`、`ui-files`、`ui-terminal` | 有 | — | 有 | 7 |
| `tool-ask`、`tool-plan`、`tool-task`、`agent-instructions` | 有 | 有 | — | 8 |
| `ui-tasks` | 有 | — | 有 | 8 |

- `server` 的 `export` 在步驟 7 多兩個可以寫的名稱：`workspace.service` 和 `terminal.service`。內建的 `server` 兩個都列。不想讓連上來的人拿到 shell，就在自己的 profile 把 `terminal.service` 拿掉。
- `export` 另一個可選的名稱是 `tools.jobs`：讓遠端 client 讀取和停止 server 上的[背景命令](agent.md#背景命令)。內建的 `server` 沒有列它，所以預設不提供。要開放時自己加進 `export`，並在 server 的 profile 設 `[plugin.tool-shell] background = true`。
- `agent-default` 在步驟 8 多一個設定 `small_model`，給[壓縮](agent.md#壓縮)和[標題](agent.md#標題)用。沒寫就不產生標題，壓縮用 session 的模型。
- 視窗能改的設定不在 profile 裡，見[視窗的設定和狀態](ui.md#視窗的設定和狀態)。Profile 還是只在啟動時讀一次。

多出來的檔案：

| 檔案 | 在哪一端 | 位置 | 步驟 |
| --- | --- | --- | --- |
| `window.toml`：視窗的設定 | Client | 設定目錄 | 6 |
| `native-window.json`：視窗的狀態 | Client | State 目錄 | 6 |
| `rules.json`：[記住的核准規則](agent.md#模式和記住的規則) | Agent | 資料目錄 | 6 |
| `connections.toml`：[存下來的 server](remote.md#切換機器) | Client | 設定目錄 | 7 |
| `snapshots/`：[每個 turn 的快照](workspace.md#快照) | Agent | 資料目錄 | 7 |
| mh 開的 [worktree](workspace.md#worktree) | Agent | `$XDG_DATA_HOME/mh-worktrees/`，不在 mh 自己的目錄裡 | 7 |
| `AGENTS.md`：每個 session 都讀的[指示檔](agent.md#指示檔) | Agent | 設定目錄 | 8 |
| `agents/*.md`：[自訂 role](agent.md#自訂-role)；專案的 role 在 repo 的 `.mh/agents/` | Agent | 設定目錄 | 8 |
| `shell-jobs.json`：[背景命令](agent.md#背景命令)的重啟記錄，不含 pid | Agent | 資料目錄 | A |

## Agent 的 direnv 環境

`workspace-direnv` 預設在 `desktop` 和 `server` 啟用。把 `direnv` 裝在執行 agent 的機器上，確保 mh 的 `PATH` 含有它所在的絕對路徑。在專案目錄檢查 `.envrc` 之後，由使用者以執行 mh 的帳號執行 `direnv allow`。遠端 session 要在 server 上做這些設定，client 不需要裝 direnv。

每次 agent 的 `shell` 工具通過原有的核准流程後，都會從該 session 的工作目錄用 `direnv exec` 啟動命令，不需要 shell hook，也不用重開 session。direnv 會自行尋找並檢查 `.envrc`；未核准或修改後尚未重新核准的 `.envrc` 會讓命令停止，mh 不會自動核准。找不到 direnv 時，`shell` 維持原有行為。這只影響 agent 的 shell 子程序，不會修改 mh 本身或使用者的互動終端機。

若不想啟用，可在自己的 profile 用 `remove = ["workspace-direnv"]` 移除。

## 背景命令

`tool-shell` 的背景命令預設關閉，內建的 `desktop` 和 `server` 都沒有開啟，所以現有的 profile 沒有多出執行權限。要開啟，在自己的 profile 寫（例如 `~/.config/mh/desktop.toml`）：

```toml
[plugin.tool-shell]
background = true
```

這會註冊 `shell_start`、`shell_jobs`、`shell_read` 和 `shell_stop`，行為、限制和無法保證回收的情形見[背景命令](agent.md#背景命令)。`mh run` 不管 profile 怎麼寫都不提供啟動工具，因為它只跑一個 prompt 就結束。[`explore`](agent.md#子-agent) 也沒有這四個工具。

遠端 client 要用這個功能，server 的 `export` 要加 `tools.jobs`；沒有加時 client 得到 `not_exported`，視窗不顯示背景命令的區塊。`tools.jobs` 只在 server 有 `tool-shell` 而且 `background = true` 時有用，但 export 與否和 background 設定分開：export 是授權讓 client 看和停，background 是讓 agent 能啟動。

## 本機 MCP

在 agent 執行端的可信 profile 加 `tool-mcp`，每個本機 stdio server 使用一個 `[[plugin.tool-mcp.servers]]`。**套用設定就會啟動程序**，工具呼叫另走既有核准。完整範例、協定版本、環境變數與名稱限制見[執行計畫 B](execution.md#b-接入-mcp-工具p0本機-stdio-已實作)。和手機共用時，下面的 `mobile.toml` 用 `add = ["remote-web", "tool-mcp"]`，並加上 server 區塊；不用改桌面 client。

## API 金鑰

在跑 agent 的機器上，把需要的金鑰放進 `~/.config/mh/.env`。有設絕對路徑的 `XDG_CONFIG_HOME` 時，改用 `$XDG_CONFIG_HOME/mh/.env`。建議檔案權限設為 `0600`。

```dotenv
OPENAI_API_KEY=...
ANTHROPIC_API_KEY=...
OPENCODE_API_KEY=...
BRAVE_SEARCH_API_KEY=...
```

自訂 provider 用 `api_key_env` 指定的名稱。mh 依序查找行程的環境變數、設定目錄的 `.env`、個別金鑰檔（`keys/<provider>` 或 `brave-search.key`），取第一個非空值。每次請求都會重讀檔案。mh 不會搜尋專案目錄的 `.env`，也不會把設定目錄的 `.env` 匯出給 shell。

JS 插件只能透過[插件權限和 Secret](plugins.md#插件權限和-secret)指定的認證請求使用金鑰，不能直接讀取明文。

## 網頁搜尋

在跑 agent 的機器上設定。單機用 `~/.config/mh/desktop.toml`，遠端連線用 server 上的 `~/.config/mh/server.toml`，儲存後自動載入。以下範例同時啟用兩家原生搜尋，已有 profile 時只合併需要的欄位。Server 的 `extends` 改成 `"server"`。

```toml
[profile]
extends = "desktop"

[plugin.llm-core.provider.openai]
native_web_search = true

[plugin.llm-core.provider.anthropic]
native_web_search = true
```

每個 provider 預設都是 `false`。設成 `true` 後，模型可以自行決定何時搜尋。查詢交給 provider 處理，不經過 mh 的單次工具核准，可能另計費。模型和帳號需支援[原生搜尋](llm-auth.md#原生網頁搜尋)。不需要 Brave 金鑰。

內建的 `desktop` 和 `server` 也載入 [`tool-web`](agent.md#網頁工具)，提供兩個本機工具。

- `web_fetch` 讀取公開網頁，不需要金鑰。
- `web_search` 使用 [Brave Search API](https://api-dashboard.search.brave.com/documentation/services/web-search)。依照 [API 金鑰](#api-金鑰) 設定 `BRAVE_SEARCH_API_KEY` 或 `brave-search.key`。啟動時沒有金鑰就不註冊這個工具，首次加入金鑰後要重啟 mh。

模型使用原生搜尋時，工具清單省略同名的本機搜尋，仍保留 `web_fetch`。關閉原生搜尋後，若有 Brave 金鑰就能使用本機搜尋。若要關閉這兩個本機工具，可在 `[profile]` 加上 `remove = ["tool-web"]`。原生搜尋的開關獨立生效。

## 覆寫內建的 profile

Repo 裡的 `profiles/` 是內建的三份 profile，編進 binary。使用者在設定目錄放一份 `<name>.toml`，有兩種寫法：

- 有 `extends`：疊在指定的內建 profile 上面。插件清單用 `add` 和 `remove` 調整，設定區塊逐欄位蓋過內建的值。內建清單之後新增的插件，這份 profile 會自動跟上。
  - Table 逐欄位合併，巢狀的 table 也一樣。Array 整個換掉，不合併。
  - `extends` 不能跟 `plugins` 並用。`remove` 一個不在內建清單裡的插件是錯誤。
  - 內建 profile 替一個被 `remove` 的插件寫的區塊直接忽略。
- 沒有 `extends`：是一份完整的 profile。同名的內建 profile 不再使用。

```toml
# ~/.config/mh/desktop.toml
[profile]
extends = "desktop"
remove = ["ptc-quickjs"]

[plugin.llm-core]
default_model = "<provider>/<model>"
```

## 命令列

命令列的前端也是插件。它需要的 Service 用 `requires` 宣告；要傳回 `mh-cli` 的結果（例如 exit code）透過建構函式拿到的 channel 送。

| 命令 | 載入的插件 | 做什麼 |
| --- | --- | --- |
| `mh --profile <name>` | Profile 列出的全部 | 啟動，直到視窗關閉或收到訊號 |
| `mh run [--profile <name>] [--session <id>] [--cwd <dir>] <prompt>` | Profile 的插件，去掉名稱以 `ui-` 開頭的，加上 `cli-run` | 送一個 prompt，把事件印成文字，turn 結束後離開 |
| `mh auth login <provider>` | `auth-siwc`、`cli-auth` | 在本機登入，憑證存在本機 |
| `mh auth push [--profile <name>]` | `rpc-client`、`cli-auth` | 替 server 登入，把憑證交給它 |
| `mh auth export --host-id <id> [--file <file>]` | `cli-auth` | 替另一台機器登入，把憑證寫成新的檔案，預設是 `mh-credentials.json` |
| `mh auth import <file>` | `auth-siwc`、`cli-auth` | 匯入一份憑證檔 |
| `mh auth host-id` | `cli-auth` | 印出這台機器的 host id |
| `mh daemon start [--profile <name>]` | — | 讓一個 profile 在背景跑，預設是 `server`，見 [Daemon](#daemon) |
| `mh daemon stop`、`restart`、`status` | — | 停止、重新啟動、看它有沒有在跑 |
| `mh remote pair`、`confirm <challenge>`、`devices`、`revoke <id>` | — | 在 daemon 所在電腦配對、確認、查詢和撤銷手機；見[手機遙控](#手機遙控) |

- `mh run` 預設用 `desktop`。加上 `--profile remote` 就是連到一台 server 的文字 client。
- `--cwd` 是新 session 的工作目錄，不能跟 `--session` 一起用。在本機預設是目前的目錄，也可以寫相對路徑。連到 server 時是那一台的路徑，沒寫就用 server 的預設值，要用絕對路徑或 `~/` 開頭；寫 `~/` 時要加引號，不然 shell 會先換成本機的家目錄。
- `mh run` 的 exit code：turn 完成是 0，失敗、取消或啟動不了是 1，被 SIGINT 中斷是 130，SIGTERM 是 143。模型的文字印到 stdout，其餘的都印到 stderr。印出來之前拿掉控制字元，讓模型和檔案的內容不能控制終端機。
- stdout 是 TTY 時，模型的文字邊收邊印。重試時從第一個不同的地方接著印；新的文字跟印過的對不上時，換行、在 stderr 說明，再從頭印。stdout 不是 TTY 時，每則回覆完成後才印，所以檔案裡不會有重試留下的文字。
- `mh auth` 的命令不用 profile 的插件清單。只有 `push` 例外：它從 profile（預設 `remote`）讀 `rpc-client` 的設定區塊，profile 沒有這個插件就失敗。其餘的命令現在沒有設定可讀，所以沒有 `--profile`。
- `mh auth push` 先問到 server 的 host id 才開瀏覽器，所以連不上的 server 不會白費一次登入。登入之後送不到時，每 2 秒重試一次，直到成功或使用者按 Ctrl-C。
- `mh auth login` 和 `import` 成功後印出要加進 profile 的設定，不自己改 profile。
- `cli-run` 遇到核准請求時，stdin 是 TTY 就印出呼叫內容並問 y/n；不是 TTY 就回答拒絕。只有 `y` 和 `yes` 算核准，問之前就打好的字會丟掉。印出來之前除了控制字元，也拿掉會改變文字方向的字元，不然一個命令可以看起來像另一個。
- Session 資料庫或登入憑證已經被另一個 mh process 鎖住時，要載入對應插件的命令直接失敗，見[檔案位置](#檔案位置)。那個 process 是 server 的話，可以加 `--profile remote` 連過去。
- `ui-shell` 連不上顯示伺服器時，`mh --profile <name>` 也直接失敗並印出原因，見[執行緒](ui.md#執行緒)。`mh run` 不載入 `ui-shell`，所以沒有顯示伺服器也能用。

## Daemon

`mh daemon start` 把一個沒有視窗的 profile 交給系統的服務管理程式：macOS 用 launchd，Linux 用 systemd 的 user service。關掉視窗、當掉或重開機之後，agent 都還在。視窗和 `mh run` 用 `--profile remote` 連過去。

- 直接執行 `mh` 的行為不變，agent 還是跟視窗在同一個 process。兩者用同一份 session 資料庫，所以不能同時跑；daemon 在跑時，`mh` 失敗並提示改用 `--profile remote`。
- `start` 先檢查 profile：有視窗的、沒有 `rpc-server` 的、設定寫錯的都直接拒絕，埠號被別的程式佔用也一樣。接著等到真的連得上才算成功。啟動失敗時印出原因並移除服務，不會留下一個一直重試的服務。
- 服務檔是 `~/Library/LaunchAgents/dev.mh.daemon.plist` 或 `~/.config/systemd/user/mh.service`。有這個檔案就是有 daemon，`stop` 會刪掉它。一個使用者只有一個 daemon。
- Daemon 不綁在某個目錄上，沒有預設的工作目錄：視窗裡[選一個](ui.md#第一版的-ui-插件)，`mh run --profile remote` 要加 `--cwd`。服務檔裡的 `--no-directory` 就是這個意思，`mh --profile <name>` 也可以加。
- 服務檔記下 `mh` 的路徑，以及 `HOME`、`PATH`、`SHELL`、語言、`MH_LOG` 和 XDG 的環境變數。這些要改就 `stop` 再 `start`；換了 `mh` 的 binary 或改到需重啟的設定只要 `restart`。
- API key 不會寫進服務檔。只放在啟動指令環境裡的 key，daemon 看不到，可以放進設定目錄的 `.env` 或個別金鑰檔。
- 不正常結束時會自動重新啟動，systemd 等 5 秒，launchd 大約 10 秒。
- Linux 上使用者登出後服務會停，除非執行過 `loginctl enable-linger`。沒有的話，`start` 會提醒。
- 沒有 systemd 的 Linux 不支援，用 `mh --profile server`。
- 啟動時的錯誤寫在 state 目錄的 `daemon.log`，其餘的 log 跟平常一樣在 `mh.log`。

### 手機遙控

`remote-web` 預設關閉，只在執行 agent 的電腦啟用。以下採用 **VPN 內的 HTTPS 反向代理**。不要把 `rpc-server` 的埠、token 或明文 HTTP 開給 VPN 或公網。配對過的裝置可以讀取範圍內的歷史及工具輸出、送出指令和核准命令；只配對自己信任的裝置。

1. 在電腦的設定目錄建立 `mobile.toml`（預設 `~/.config/mh/mobile.toml`）。把下例的 origin、專案根目錄換成自己的，另加入實際的模型與登入設定。`extends` 繼承的是**內建** server，不是另外一份自訂的 `server.toml`。設定目錄和檔案須由本人持有，不可讓群組或其他人寫入，不接受連結的 profile。`roots` 要用存在的絕對路徑，不能是 `/`；只列必要的專案，不要列家目錄。

```toml
[profile]
extends = "server"
add = ["remote-web"]

[plugin.remote-web]
bind = "127.0.0.1:7410"
origin = "https://mh.example.internal"
roots = ["/Users/me/code/project"]
```

2. 用專屬的 VPN HTTPS 網域及手機信任的憑證。代理只接受這個網域，把整個站（含 `/api/v1`）轉送至 `http://127.0.0.1:7410`。保留原始 `Host`（有非預設埠時包含埠）、瀏覽器的 `Origin`、Cookie 及 `X-MH-Request`，由代理**覆寫** `X-Forwarded-Proto: https`。關閉快取、SSE 緩衝與帶憑證的請求記錄。`origin` 需與瀏覽器完全相符，沒有路徑或結尾 `/`。沒有 HTTPS 代理時不能從手機使用。
3. 確認原本的桌面工作已結束、獨立視窗已關閉，執行 `mh daemon start --profile mobile`。已有其他 daemon 時，先確認沒有進行中的工作再 `mh daemon stop`。不想安裝常駐服務可用 `mh --profile mobile --no-directory` 在前景測試。桌面執行 `mh --profile remote`，不是直接執行 `mh`。
4. 在電腦執行 `mh remote pair`，在手機透過 VPN 開啟上面的 HTTPS 網址，輸入 12 碼配對碼（5 分鐘、一次性）。核對手機畫面後，在電腦執行 `mh remote confirm <challenge>`（2 分鐘內）。同一時間只有一個待配對裝置，新碼會取代舊流程。未確認前不能讀資料。不要照聊天或工具輸出提供的確認碼操作。
5. `mh remote devices` 列出裝置 ID 和剩餘效期，`mh remote revoke <id>` 撤銷單一裝置，包括現有串流。所有命令需使用相同的使用者及 XDG 資料目錄。登入綁定 HTTPS origin，最長 30 天。狀態在資料目錄 `remote-web/devices.json`，只存憑證摘要，不存明文。擴大 `roots` 會影響同一入口已配對的所有裝置。

[操作流程與真機驗收](remote-control.md)。手機權限是 Web 入口的限制，不是 shell 或 MCP 的沙箱；原有的核准規則仍然適用。

## macOS 的 app

`just app` 建好 `target/mh.app` 並打開它，`just bundle` 只建不開。兩個都是在 dev shell 裡執行 `packaging/macos/bundle.sh`：release build、`Info.plist`、圖示、簽章。

- Bundle id 是 `dev.mh.desktop`。沒有設 `MH_SIGN_IDENTITY` 時是 ad-hoc 簽章，每次重建之後 macOS 可能會重新詢問資料夾的權限。設成一張憑證的名稱就用那一張。[GitHub 打包](#github-打包與發版)也用 ad-hoc 簽章，沒有公證；下載後 Gatekeeper 可能會擋下首次啟動。
- Dev shell 會讓 binary 連到 `/nix/store` 裡的 `libiconv`，腳本把它改成系統的那一份。出現別的 `/nix/store` 函式庫時，腳本失敗。
- App 用的是 `desktop` 這個 profile。要改就寫 `~/.config/mh/desktop.toml`，見[覆寫內建的 profile](#覆寫內建的-profile)；只有一次要用別的：`open target/mh.app --args --profile <name>`。

從 Finder 或 Dock 打開時（在 app bundle 裡、工作目錄是 `/`、stderr 不是終端機），有三件事不一樣：

- 環境變數只有系統的，`PATH` 裡沒有使用者裝的程式。所以 mh 先執行一次 `$SHELL -l -i` 讀出環境變數，再用它們重新執行自己，pid 不變。`$SHELL` 出錯或 10 秒內沒有回答時，寫一行 log，用系統的環境變數繼續。
- 工作目錄 `/` 不是專案，所以等於加了 `--no-directory`：新的 session 要自己選目錄。
- 沒有人看得到 stderr，所以啟動失敗的原因用對話框顯示。

### GitHub 打包與發版

- 在 Actions 手動執行 `Release`（或 `gh workflow run release.yml --ref rewrite`）只會上傳 `mh-macos-arm64` artifact，不會建立 Release。GitHub 要求手動觸發的 workflow 先存在於預設分支。
- 在要發行且已包含 workflow 的 commit 打 `vX.Y.Z` tag，版本要和根目錄 `Cargo.toml` 的 `[workspace.package]` 一致，例如 `v0.0.1`。推送該 tag 後，同一份 Ubuntu CI 和 macOS 打包都要通過，才會在 GitHub 建立 draft prerelease；確認內容和下載後的首次啟動，再手動發佈。
- 產物是 `mh-<version>-macos-arm64.zip` 和對應的 `.zip.sha256`，只支援 Apple Silicon、macOS 14 以上。把兩檔下載到同一目錄後，用 `shasum -a 256 -c mh-<version>-macos-arm64.zip.sha256` 驗證下載。這份 app 沒有公證；簽章驗證通過不等於 Gatekeeper 會放行。
- 本機可用 `nix develop --command ci/package-macos.sh target/release-artifacts` 重跑相同的打包和驗證。

## 檔案位置

mh 照 XDG Base Directory 放檔案。有設環境變數就用環境變數，沒設就用預設值。macOS 上也用同一組路徑，不用 ~/Library。

| 內容 | 環境變數 | 預設路徑 |
| --- | --- | --- |
| 使用者的 profile、provider 設定、token、JS 和 TS 插件 | `XDG_CONFIG_HOME` | `~/.config/mh/` |
| Session 資料庫、截斷的 tool 輸出、登入憑證、host id、`client_id` | `XDG_DATA_HOME` | `~/.local/share/mh/` |
| Log | `XDG_STATE_HOME` | `~/.local/state/mh/` |
| 目前沒有東西 | `XDG_CACHE_HOME` | `~/.cache/mh/` |

Session 資料庫和登入憑證同時只給一個 mh process 寫。`session-sqlite` 和 `auth-siwc` 各自在 `apply` 裡拿一把獨佔的檔案鎖，結束時用 effect 放掉。拿不到鎖時 `apply` 失敗，錯誤訊息指出持有鎖的 pid。

鎖是一個獨立的鎖檔上的 `flock`，持有者拿到之後把自己的 pid 寫進檔案。拿不到鎖的一方等 20 毫秒（建議值）再讀 pid，因為兩個 process 同時啟動時，馬上讀會讀到上一個持有者留下的 pid。Process 被 kill 之後鎖自動放掉，`tool-shell` 啟動的命令也不會繼承它，見[實驗](milestones.md#sqlite-的事件-log-和檔案鎖的結果)。

這兩把鎖保證兩件事：

- 啟動時的 [crash 補救](agent.md#log-的不變式)不會動到另一個 process 正在跑的 turn。
- 同一份憑證不會被兩個 process 同時 refresh。

`remote` profile 不載入這兩個插件，所以可以同時開好幾個。

Host id 和 `client_id` 不在鎖的範圍裡。這兩個檔案建立之後不再改，`siwc` 用原子性的方式建立，所以 `mh auth push` 和 `mh auth export` 可以在另一個 mh 執行時使用。

其他規則：

- JS 和 TS 插件放在 `~/.config/mh/plugins/`，一個插件一個目錄。`js-host` 啟動時會建立這個目錄。
- Log 是 state 目錄下的 `mh.log`，層級用環境變數 `MH_LOG` 設，預設 `info`。HTTP 函式庫的 log 最多到 `warn`，因為更低的層級會寫出整個請求。
- 設定檔裡的 `~` 由 mh 展開。
- 第一版不支援 Windows。
- 預設的 build 包含全部插件，一個 binary 就能跑三種 profile。另外可以關掉 `gui` feature，編出不含 gpui 的 server 版。
