# 參考資料

| 主題 | 來源 | 跟這份 spec 的關係 |
| --- | --- | --- |
| 插件模型 | [Cordis](https://github.com/cordiverse/cordis) | Scope、effect、Service 撤回的原型 |
| Cordis 的 Rust 移植 | [cordis-rs README](https://raw.githubusercontent.com/dshbox/cordis-rs/406e2acf728453ec2f4fe7cda9f040eca52c32f5/README.md) | 搬到 Rust 時哪些語意被改掉 |
| 全插件的 harness | [DeepSeek Harness 架構文件](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/architecture.md) | Agent loop 做成插件、profile、事件 log 的先例 |
| JS 引擎 | [rquickjs 的 Promise 模組](https://docs.rs/rquickjs/0.4.1/rquickjs/promise/index.html) | Promise 和 Rust future 互轉 |
| 沒選的 JS 引擎 | [MicroQuickJS](https://github.com/bellard/mquickjs) | 只支援接近 ES5 的子集 |
| 遠端 trait | [remoc rtc](https://docs.rs/remoc/latest/remoc/rtc/index.html) | 之後寫 `#[service(remote)]` 時的參考 |
| Client 與 server 分離 | [opencode server 文件](https://opencode.ai/docs/server/) | 前端只是 server 的 client |
| 原生元件過不了程序邊界 | [Pi 的 RPC extension UI](https://pi.dev/docs/latest/rpc-extension-ui) | UI contract 要是資料的理由 |
| 描述式 UI | [A2UI](https://github.com/google/A2UI) | 元件 catalog 的做法 |
| gpui 獨立 | [GPUI Goes Standalone](https://appdevelopermagazine.com/Rust-UI-Framework-GPUI-Goes-Standalone/) | 0.3.0、Apache 2.0、獨立 repo |
| gpui 元件庫 | [GPUI Kit](https://github.com/longbridge/gpui-component) | Dock、virtual list、markdown、diff |
| iced 的 API 變動 | [iced PR #3495](https://github.com/iced-rs/iced/pull/3495) | `view` 改成回傳 `impl Widget` |
| GUI 效能比較 | [Benchmarking GUI Frameworks](https://blog.zortax.de/posts/benchmarking-gui-frameworks) | iced 0.14 和 gpui 在大量元素下的差異 |
| WASM 的 async | [WASI 0.3](https://wasi.dev/releases/wasi-p3) | 之後加 WASM 插件時的基礎 |
