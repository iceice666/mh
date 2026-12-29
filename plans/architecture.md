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
        impls["<b>Agent 這一層的實作</b><br>session-sqlite · llm-core · tools-core<br>auth-siwc · contrib-core"]
        jshost["<b>js-host</b><br>每個 JS 插件一個 QuickJS runtime"]
        rpcserver["<b>rpc-server</b><br>把請求轉給本機的 Service"]
        coreserver["<b>mh-core</b><br>Scope、Service、事件、task"]
        agent ~~~ impls ~~~ jshost ~~~ rpcserver ~~~ coreserver
    end
    rpcclient <-->|"AgentService · AuthService · UiFeed<br>（WebSocket）"| rpcserver
```

UI 和 agent 之間只有一條連線，上面走 `AgentService`、`AuthService`、`UiFeed` 三個 contract。`desktop` profile 把兩邊的插件放進同一個 process，不載入 `rpc-client` 和 `rpc-server`。

單機使用時，`desktop` profile 把兩邊的插件放進同一個 process，UI 插件直接拿到本機的 Service。UI 插件的程式碼在兩種情況下完全相同。

## Repository 結構

一個 Cargo workspace，分成核心、contract、插件三層。依賴方向只有一個：插件依賴 contract 和核心，contract 可以依賴核心，核心不依賴 contract 和插件。

定義事件的 contract crate 必須依賴 `mh-core`：`Event` trait 在 `mh-core`，Rust 的 orphan rule 不允許由第三個 crate 替別人的型別實作它。沒有事件的 contract 不依賴核心，例如 `contracts/auth`。

```text
mh/
├── crates/
│   ├── mh-core/                 # Runtime、Context、scope、Service、事件、task
│   ├── mh-profile/              # 讀 TOML、解析插件清單、XDG 路徑
│   ├── mh-cli/                  # binary；列出所有編進來的插件
│   ├── siwc/                    # Sign in with ChatGPT 的登入流程；是函式庫，不是插件
│   └── ui-native-api/           # 綁定 gpui 的 View 型別；是函式庫，不是插件
├── contracts/
│   ├── agent/                   # AgentService、AgentRegistry、Approvals、Session 事件型別
│   ├── auth/                    # AuthService
│   ├── llm/
│   ├── tools/
│   ├── session/
│   └── ui/                      # UiShell、UiRegistry、UiFeed、slot、貢獻、Action
├── plugins/
│   ├── agent-default/
│   ├── approval-default/
│   ├── contrib-core/            # 提供 UiRegistry 和 UiFeed
│   ├── session-sqlite/
│   ├── llm-core/
│   ├── llm-openai-chat/
│   ├── llm-openai-responses/
│   ├── llm-anthropic-messages/
│   ├── auth-siwc/               # 保管和 refresh 憑證；提供 AuthService
│   ├── tools-core/
│   ├── tool-fs/
│   ├── tool-shell/
│   ├── ptc-quickjs/             # run_script tool
│   ├── js-host/                 # QuickJS、oxc 轉譯
│   ├── rpc-server/
│   ├── rpc-client/
│   ├── ui-shell/
│   ├── ui-chat/
│   ├── ui-sessions/
│   ├── ui-status/
│   └── ui-auth/                 # 登入 Command
├── profiles/
│   ├── desktop.toml
│   ├── server.toml
│   └── remote.toml
├── js/
│   └── types/                   # 給 JS 和 TS 插件用的 .d.ts
├── flake.nix                    # dev shell，包括 Rust toolchain
└── flake.lock                   # 釘住 Rust 版本
```

- `mh-core` 的依賴清單裡不能出現 `contracts/` 或 `plugins/` 底下的任何 crate。CI 檢查這一條。
- gpui 只能出現在 `ui-native-api` 和名稱以 `ui-` 開頭的插件裡。CI 也檢查這一條。
- Rust toolchain 全部由 `flake.nix` 定義，版本由 `flake.lock` 釘住，不用 `rust-toolchain.toml`。要釘住是因為 gpui 不保證最低支援的 Rust 版本。CI 也在同一個 dev shell 裡跑。
- `siwc` 只依賴 `contracts/auth` 的資料型別，不依賴 `mh-core`，所以 `contracts/auth` 也不能依賴 `mh-core`。用它的有 `mh-cli`、`auth-siwc`、`ui-auth`。
