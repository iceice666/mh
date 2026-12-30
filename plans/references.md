# 參考資料

| 主題 | 來源 | 跟這份 spec 的關係 |
| --- | --- | --- |
| 插件模型 | [Cordis](https://github.com/cordiverse/cordis) | Scope、effect、Service 撤回的原型 |
| Cordis 的 Rust 移植 | [cordis-rs README](https://raw.githubusercontent.com/dshbox/cordis-rs/406e2acf728453ec2f4fe7cda9f040eca52c32f5/README.md) | 搬到 Rust 時哪些語意被改掉 |
| 全插件的 harness | [DeepSeek Harness 架構文件](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/architecture.md) | Agent loop 做成插件、profile、事件 log 的先例 |
| JS 引擎 | [rquickjs 的 Promise 模組](https://docs.rs/rquickjs/0.15.0/rquickjs/promise/index.html) | Promise 和 Rust future 互轉 |
| 沒選的 JS 引擎 | [MicroQuickJS](https://github.com/bellard/mquickjs) | 只支援接近 ES5 的子集 |
| TypeScript 轉譯 | [oxc](https://github.com/oxc-project/oxc) | 只去掉型別；每週發版，要求的 Rust 版本很新 |
| 遠端 trait | [remoc rtc](https://docs.rs/remoc/latest/remoc/rtc/index.html) | 之後寫 `#[service(remote)]` 時的參考 |
| Client 與 server 分離 | [opencode server 文件](https://opencode.ai/docs/build/api) | 前端只是 server 的 client |
| Gateway 的模型表 | [OpenCode Zen 文件](https://opencode.ai/docs/console/models/)（現在叫 Console models）、[OpenCode Go 文件](https://opencode.ai/docs/console/go/) | 每個模型的原生協定和端點 |
| Sign in with ChatGPT | [OpenAI 的 token sharing 文件](https://developers.openai.com/siwc/token-sharing-open-source) | 登入、host id、搬憑證、方案額度的請求限制 |
| 原生元件過不了程序邊界 | [Pi 的 RPC extension UI](https://docs.earendil.com/pi/latest/rpc-extension-ui) | UI contract 要是資料的理由 |
| 描述式 UI | [A2UI](https://github.com/a2ui-project/a2ui) | 元件 catalog 的做法 |
| gpui 獨立 | [GPUI Goes Standalone](https://appdevelopermagazine.com/rust-ui-framework-gpui-goes-standalone/) | 0.3.0、Apache 2.0、獨立 repo |
| gpui 元件庫 | [GPUI Kit](https://github.com/longbridge/gpui-kit) | Dock、virtual list、markdown、diff；crate 名稱是 `gpui-component` |
| iced 的 API 變動 | [iced PR #3495](https://github.com/iced-rs/iced/pull/3495) | `view` 改成回傳 `impl Widget` |
| GUI 效能比較 | [Benchmarking GUI Frameworks](https://blog.zortax.de/posts/benchmarking-gui-frameworks) | iced 0.14 和 gpui 在大量元素下的差異 |
| WASM 的 async | [WASI 0.3](https://wasi.dev/releases/wasi-p3) | 之後加 WASM 插件時的基礎 |

## 重新設計 GUI 時對照的 app

2026-12-30 讀的。內容來自各家的文件和 changelog，沒有逐頁複核，也沒有實際操作每一個 app。它們是[步驟 6 到 8](milestones.md#6-視窗和對話) 的功能清單的依據。

| App | 來源 | 看了什麼 |
| --- | --- | --- |
| Claude Code 桌面版 | [文件](https://code.claude.com/docs/en/desktop.md)、[改版的說明](https://claude.com/blog/claude-code-desktop-redesign) | Session 側欄、面板、輸入框底下那一排、權限模式、核准的四種答案、diff 的行內留言 |
| Codex | [功能](https://learn.chatgpt.com/docs/features)、[review](https://learn.chatgpt.com/docs/code-review)、[權限模式](https://learn.chatgpt.com/docs/permission-modes) | 照專案分組的清單、右側面板、排隊和插話、review 的範圍、worktree |
| Cursor | [Changelog](https://cursor.com/changelog) | 清單的狀態、tool 呼叫的顯示密度、checkpoint、從某個 turn fork |
| Antigravity | [側面板](https://antigravity.google/docs/side-panel)、[review](https://antigravity.google/docs/review-changes)、[權限](https://antigravity.google/docs/permissions) | 面板的分頁、review、權限的預設組合 |
| Zed | [Agent panel](https://zed.dev/docs/ai/agent-panel)、[平行的 agent](https://zed.dev/docs/ai/parallel-agents)、[tool 的權限](https://zed.dev/docs/ai/tool-permissions) | Thread 清單、佇列裡每一則的操作、核准時記住命令的樣式、系統通知 |
| opencode | [Changelog](https://opencode.ai/changelog)、[權限](https://opencode.ai/docs/permissions)、[快照](https://opencode.ai/docs/snapshots) | 對話的顯示密度、問題的卡片、review 的留言、用快照還原檔案 |
| T3 Code、Conductor | [T3 Code 的 thread 側欄](https://t3.codes/docs/thread-sidebar)、[Conductor 的文件](https://www.conductor.build/docs/) | 一個 client 看好幾台機器、以 worktree 為單位的工作區 |
