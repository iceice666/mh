# Profile 與設定

一個 profile 是一份 TOML：列出要啟用的插件，再給各插件自己的設定區塊。同一個 binary 用 `mh --profile <name>` 切換。

| Profile | 插件 | 用途 |
| --- | --- | --- |
| `desktop` | Agent 全套加 UI 全套 | 單機使用 |
| `server` | Agent 全套加 `rpc-server` | 跑在遠端機器上，沒有視窗 |
| `remote` | `rpc-client` 加 UI 全套 | 連到一台 server |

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
    "ptc-quickjs",
    "agent-default",
    "approval-default",
    "contrib-core",
    "js-host",
    "ui-shell",
    "ui-chat",
    "ui-sessions",
    "ui-status",
    "ui-auth",
]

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
plugins = ["rpc-client", "ui-shell", "ui-chat", "ui-sessions", "ui-status", "ui-auth"]

[plugin.rpc-client]
url = "ws://my-server:7400"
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
    "ptc-quickjs",
    "agent-default",
    "approval-default",
    "contrib-core",
    "js-host",
    "rpc-server",
]

[plugin.rpc-server]
bind = "127.0.0.1:7400"
token_file = "~/.config/mh/token"
export = ["agent", "auth", "ui"]
allow_remote_credential_import = false
```

規則：

- 啟動順序由 `requires` 決定，不由清單順序決定。
- 列出的插件找不到、或設定區塊有不認識的欄位時，啟動失敗並指出是哪一行。
- 啟動完成後仍有插件停在 Pending，`mh` 印出它在等哪個 Service。
- 插件的設定型別由插件自己定義。`mh-cli` 把對應的區塊交給插件的建構函式，核心不經手設定。

上面的埠號和數值是示意，還沒定。

## 檔案位置

mh 照 XDG Base Directory 放檔案。有設環境變數就用環境變數，沒設就用預設值。macOS 上也用同一組路徑，不用 ~/Library。

| 內容 | 環境變數 | 預設路徑 |
| --- | --- | --- |
| 使用者的 profile、provider 設定、token、JS 和 TS 插件 | `XDG_CONFIG_HOME` | `~/.config/mh/` |
| Session 資料庫、登入憑證、host id | `XDG_DATA_HOME` | `~/.local/share/mh/` |
| Log | `XDG_STATE_HOME` | `~/.local/state/mh/` |
| 轉譯後的 TS | `XDG_CACHE_HOME` | `~/.cache/mh/` |

Repo 裡的 `profiles/` 是內建的三份 profile。使用者在設定目錄放同名的檔案就會蓋過內建的。

- 內建的三份 profile 編進 binary。設定目錄有同名的檔案時，用設定目錄的。
- JS 和 TS 插件放在 `~/.config/mh/plugins/`。
- 設定檔裡的 `~` 由 mh 展開。
- 第一版不支援 Windows。
- 預設的 build 包含全部插件，一個 binary 就能跑三種 profile。另外可以關掉 `gui` feature，編出不含 gpui 的 server 版。
