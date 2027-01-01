# 架構總覽

所有功能都是插件。核心在每個 process 的最底層，只管 scope、Service、事件和 task。下圖是 UI 和 agent 分在兩台機器時的樣子。

```mermaid
flowchart LR
    subgraph client["Client process（remote profile）"]
        direction TB
        uiplugins["<b>UI 插件</b><br>ui-chat · ui-sessions · ui-status · ui-auth<br>只依賴 contract<br>不知道 agent 在哪一台機器"]
        uishell["<b>ui-shell</b><br>開視窗，管理 slot，顯示 UiFeed 的內容"]
        rpcclient["<b>rpc-client</b><br>以代理的方式提供三個可遠端的 contract"]
        coreclient["<b>mh-core</b><br>Scope、Service、事件、task"]
        uiplugins ~~~ uishell ~~~ rpcclient ~~~ coreclient
    end
    subgraph server["Server process（server profile）"]
        direction TB
        agent["<b>agent-default</b><br>Agent loop，提供 AgentService"]
        impls["<b>Agent 這一層的實作</b><br>session-sqlite · llm-core · tools-core<br>auth-siwc · contrib-core · host-admin"]
        jshost["<b>js-host</b><br>每個 JS 插件一個 QuickJS runtime"]
        rpcserver["<b>rpc-server</b><br>把請求轉給本機的 Service"]
        coreserver["<b>mh-core</b><br>Scope、Service、事件、task"]
        agent ~~~ impls ~~~ jshost ~~~ rpcserver ~~~ coreserver
    end
    rpcclient <-->|"AgentService · AuthService · UiFeed<br>（WebSocket）"| rpcserver
```

UI 和 agent 之間只有一條連線，上面走 `AgentService`、`AuthService`、`UiFeed` 三個 contract。

圖是第一版的樣子。[步驟 7](milestones.md#7-工作區和終端機) 之後，同一條連線上多兩個 contract：`WorkspaceService` 和 `TerminalService`。Server 那一端多 `workspace-git` 和 `terminal-pty`，client 那一端多 `ui-review`、`ui-files` 和 `ui-terminal`。

單機使用時，`desktop` profile 把兩邊的插件放進同一個 process，不載入 `rpc-client` 和 `rpc-server`，UI 插件直接拿到本機的 Service。UI 插件的程式碼在兩種情況下完全相同。

## Repository 結構

一個 Cargo workspace，分成核心、contract、插件三層。依賴方向只有一個：插件依賴 contract 和核心，contract 可以依賴核心，核心不依賴 contract 和插件。這裡的核心指 `mh-core`。`crates/` 底下的 `siwc`、`llm-http`、`data-lock`、`rpc-protocol` 和 `ui-native-api` 是給插件用的函式庫，可以依賴 contract。

定義事件或 registry 的 contract crate 必須依賴 `mh-core`。`Event` trait 在 `mh-core`，Rust 的 orphan rule 不允許由第三個 crate 替別人的型別實作它；[registry](contracts.md#registry) 的方法則用到 `mh-core` 的 `Context` 和 `Callback`。兩者都沒有的 contract 不依賴核心，例如 `contracts/auth`。

Contract 之間的依賴也只有一個方向：

- `auth` 和 `session` 在最底下，不依賴其他 contract。`session` 放 `SessionId`、`TurnId`、`AgentId` 這些 id，`auth` 放 `ProviderId`。
- `tools` 和 `llm` 在中間，互不依賴。`Llm` 用自己的型別描述 tool，由 `agent-default` 從 `ToolInfo` 轉過去。
- `agent` 在最上面。
- `ui` 只依賴 `session`，`remote` 不依賴其他 contract。
- 步驟 7 的 `workspace` 和 `terminal` 只依賴 `session`。`RequestKey` 因此從 `agent` 搬到 `session`。
- `SessionStore` 存的是事件的種類和 JSON，所以 `session` 不用認識 `agent` 裡的事件型別。

```text
mh/
├── crates/
│   ├── mh-core/                 # Runtime、Context、scope、Service、事件、task
│   ├── mh-profile/              # 讀 TOML、解析插件清單、XDG 路徑
│   ├── mh-cli/                  # binary；列出所有編進來的插件
│   ├── llm-http/                # 協定插件共用的 HTTP、SSE 和錯誤分類；是函式庫，不是插件
│   ├── llm-testkit/             # 協定插件的測試用的假 server
│   ├── data-lock/               # 資料目錄的檔案鎖；session-sqlite 和 auth-siwc 共用
│   ├── fs-confine/              # 步驟 7：路徑的限制，從 tool-fs 搬出來；workspace-git 也用
│   ├── term-screen/             # 步驟 7：終端機的畫面，包著 alacritty_terminal；terminal-pty 和 ui-terminal 共用
│   ├── js-engine/               # 一條執行緒上的 QuickJS 和它的上限；js-host 和 ptc-quickjs 共用
│   ├── rpc-protocol/            # rpc-server 和 rpc-client 共用的訊息、方法和 token 檔案
│   ├── siwc/                    # Sign in with ChatGPT 的登入流程；是函式庫，不是插件
│   └── ui-native-api/           # ViewHost、View 型別、啟動 gpui 的程式；是函式庫，不是插件
├── contracts/
│   ├── agent/                   # AgentService、AgentRegistry、Approvals、Session 事件型別、context.build
│   ├── auth/                    # AuthService、Credentials、ProviderId
│   ├── llm/                     # Llm、LlmProtocols、訊息和串流型別
│   ├── tools/                   # ToolRegistry、ToolDef、ToolCx、tool.before、tool.after
│   ├── session/                 # SessionStore、SessionId 這些 id
│   ├── remote/                  # 連線狀態的事件；步驟 7 加 Connections
│   ├── terminal/                # 步驟 7：TerminalService
│   ├── ui/                      # UiShell、UiRegistry、UiFeed、slot、貢獻、Action
│   └── workspace/               # 步驟 7：WorkspaceService
├── plugins/
│   ├── agent-default/
│   ├── agent-instructions/      # 步驟 8：把 AGENTS.md 放進 context
│   ├── approval-default/
│   ├── contrib-core/            # 提供 UiRegistry 和 UiFeed
│   ├── host-admin/              # 停用和啟用插件的 Command；建構時拿到 Runtime
│   ├── session-sqlite/
│   ├── llm-core/
│   ├── llm-openai-chat/
│   ├── llm-openai-responses/
│   ├── llm-anthropic-messages/
│   ├── auth-siwc/               # 保管和 refresh 憑證；提供 AuthService 和 Credentials
│   ├── tools-core/              # ToolRegistry、tool 呼叫的流程、read_output
│   ├── tool-fs/
│   ├── tool-shell/
│   ├── tool-mcp/                # 可選：本機 stdio server 的工具
│   ├── tool-ask/                # 步驟 8：ask_user
│   ├── tool-plan/               # 步驟 8：update_plan、propose_plan
│   ├── tool-task/               # 步驟 8：task 和 explore 這個 agent 定義
│   ├── workspace-git/           # 步驟 7：提供 WorkspaceService；檔案、git、快照、worktree
│   ├── terminal-pty/            # 步驟 7：提供 TerminalService
│   ├── ptc-quickjs/             # run_script tool
│   ├── js-host/                 # QuickJS、oxc 轉譯
│   ├── remote-web/              # 可選：手機網頁、裝置授權、JSON 和 SSE
│   ├── rpc-server/
│   ├── rpc-client/
│   ├── cli-run/                 # 命令列前端：送 prompt、印事件、回答核准
│   ├── cli-auth/                # 命令列的登入、匯出、匯入、push
│   ├── ui-shell/
│   ├── ui-chat/
│   ├── ui-sessions/
│   ├── ui-status/
│   ├── ui-auth/                 # 登入 Command
│   ├── ui-review/               # 步驟 7
│   ├── ui-files/                # 步驟 7
│   ├── ui-terminal/             # 步驟 7
│   └── ui-tasks/                # 步驟 8
├── profiles/
│   ├── desktop.toml
│   ├── server.toml
│   └── remote.toml
├── js/
│   ├── mobile-web/              # 手機瀏覽器靜態資源，不在 js-host 執行
│   ├── types/                   # 給 JS 和 TS 插件用的 .d.ts 和 tsconfig.json
│   └── examples/                # 範例插件
├── packaging/
│   └── macos/                   # 建 mh.app 的腳本、Info.plist、圖示
├── justfile                     # 常用的命令：app、bundle、check
├── plans/                       # 這份 spec；mockups/ 是視窗的 mockup
├── flake.nix                    # dev shell，包括 Rust toolchain
└── flake.lock                   # 釘住 Rust 版本
```

- `mh-core` 不依賴 workspace 裡的任何其他 crate。只禁止 `contracts/` 和 `plugins/` 不夠：`crates/` 底下的函式庫可以依賴 contract，核心依賴它們就間接依賴了 contract。
- `crates/` 底下只有 `mh-cli` 可以依賴插件。
- Contract 不依賴插件。`crates/` 底下它只能依賴 `mh-core`。
- 每個 contract 能依賴哪些 contract，照上面的層次寫成 `ci/check-deps.jq` 裡的一張表。新的 contract 目錄要先加進那張表和這一節，沒加的話 CI 會失敗。
- gpui 只能出現在 `ui-native-api` 和名稱以 `ui-` 開頭的插件的直接依賴裡；它的平台後端 `gpui_platform` 只能出現在 `ui-native-api`。`mh-cli` 要在主執行緒啟動 gpui，所以在 `gui` feature 底下依賴 `ui-native-api`，自己不直接依賴 gpui，見[執行緒](ui.md#執行緒)。
- 這一節的依賴規則都由 CI 用 `ci/check-deps.sh` 檢查。它看直接依賴，dev 和 build 的依賴也算。
- Rust toolchain 全部由 `flake.nix` 定義，版本由 `flake.lock` 釘住，不用 `rust-toolchain.toml`。要釘住是因為 gpui 不保證最低支援的 Rust 版本，而 oxc 要求的版本又緊跟最新的 stable。CI 也在同一個 dev shell 裡跑。
- rusqlite 的 `bundled` 和 reqwest 預設的 rustls 都只需要 dev shell 已經有的 C compiler，不用再加套件，見[實驗](milestones.md#開工前的實驗)。
- gpui 在 Linux 上需要的系統函式庫也放進同一個 dev shell。[實驗](milestones.md#gpui-加-tokio-的結果)的 binary 連結 `libxcb`、`libxkbcommon` 和 `freetype`，另外在執行期才載入 `wayland`、`vulkan-loader` 和 `libglvnd`，所以後面這三個要放進 `LD_LIBRARY_PATH`。少了 `wayland` 的函式庫，gpui 連不上 Wayland。
- gpui、GPUI Kit 和 oxc 都還在頻繁發版，釘在確切的版號。升級其中一個，或升級 `flake.lock` 裡的 Rust，要當成同一次修改一起驗證。
- 整個 workspace 禁止 `unsafe`。唯一的例外是 `js-engine` 裡計數的 allocator，那是 rquickjs 的 `unsafe trait`。
- `siwc` 只依賴 `contracts/auth` 的資料型別，不依賴 `mh-core`，所以 `contracts/auth` 也不能依賴 `mh-core`。用它的有 `cli-auth`、`auth-siwc`、`ui-auth`。
