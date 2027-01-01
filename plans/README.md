# mh 重寫版 Spec

2026-12-29 · Brian Duan

mh 是一個用插件組出 agent harness 的 Rust runtime。Coding agent、原生 GUI、遠端控制都只是不同的插件組合，核心不認識 LLM。

這份 spec 描述重寫版，跟原本的 mh 程式碼無關。標成「建議」的內容還沒經過確認。

前五個步驟是第一版，已經做完。步驟 6 到 8 是 2026-12-30 重新設計 GUI 之後加的，2026-12-31 做完；每一步測了什麼、沒測什麼、跟 spec 哪裡不一樣，寫在 [milestones.md](milestones.md) 各步驟的結果裡。各檔裡還標著「步驟 6」到「步驟 8」的地方，是說那一段是哪一步加的。

拆自 Claude Doc 上的原稿（rev 77）。之後的修改只寫在這裡，沒有同步回原稿。

## 檔案

| 檔案 | 內容 |
| --- | --- |
| [milestones.md](milestones.md) | 開工前的實驗和結果、八個步驟和完成條件；實作進度記在這裡 |
| [execution.md](execution.md) | 執行能力：背景命令、本機 MCP 已實作；跨 turn 子 agent、長任務上下文待做 |
| [auto-mode.md](auto-mode.md) | 自動審查研究與提案：授權依據、單次裁決、沙箱如何影響判斷 |
| [capos-integration.md](capos-integration.md) | capOS 整合提案：可選的 shell 執行後端、能力上限、變更審閱與驗收 |
| [decisions.md](decisions.md) | 每個決策的選擇和狀態、還沒確認的建議值 |
| [architecture.md](architecture.md) | Process 之間的關係、Repository 結構、依賴規則 |
| [runtime-core.md](runtime-core.md) | `mh-core`：Plugin、primitive、生命週期、事件 |
| [contracts.md](contracts.md) | Local 和可遠端的 contract、Service 的名稱、registry、版本、給 JS 的介面 |
| [plugins.md](plugins.md) | Rust 插件、JS 插件、programmatic tool calling |
| [agent.md](agent.md) | `AgentService`、session 事件、agent loop、tool、tool 核准 |
| [llm-auth.md](llm-auth.md) | LLM provider、Sign in with ChatGPT、在 server 上登入 |
| [remote.md](remote.md) | `rpc-server`、`rpc-client`、訊息格式、連線狀態、失敗語意 |
| [remote-control.md](remote-control.md) | 手機遙控：RC1～RC3 已實作，使用者實測可用；[啟用與配對](profiles.md#手機遙控) |
| [ui.md](ui.md) | Slot、貢獻、執行緒、gpui；步驟 6 到 8 的版面、設定、通知和 UI 插件 |
| [workspace.md](workspace.md) | 步驟 7：`WorkspaceService`、快照、worktree、`TerminalService` |
| [mockups/](mockups/) | 視窗的 mockup：HTML 和截圖 |
| [profiles.md](profiles.md) | 三份 profile、設定規則、命令列、檔案位置 |
| [references.md](references.md) | 外部資料 |

## 目標與非目標

目標：

- 核心只管四件事：插件生命週期、Service、事件、task。
- 同一個 binary 靠 profile 組成 desktop、headless server、remote client 三種應用。
- 插件可以用 Rust（靜態連結）或 JavaScript 或 TypeScript（QuickJS）寫。
- JS 和 TS 插件可以[宣告底部面板](plugins.md)，由視窗繪製並回傳按鈕操作。
- UI 和 agent 可以跑在不同機器上，斷線重連不掉事件。
- 每個註冊、task、資源都有明確的擁有者，插件卸載後不留東西。
- 視窗至少對齊主流的 coding agent 桌面 app。這是步驟 6 到 8 的目標，第一版只有骨架。

第一版不做：

- Rust 插件的動態載入和熱重載。
- WASM 插件。
- TUI、Web、Discord 這些其他前端。之後另排了[手機版 Web](remote-control.md)。
- 任意 Service 的遠端代理；遠端只開 agent、登入、agent 端插件的 UI 貢獻這三條。步驟 7 再開檔案和終端機兩條。
- 遠端的檔案瀏覽和終端機。排在步驟 7。
- 產生 RPC stub 和 JS binding 的 proc macro。RPC 的排在步驟 7。
