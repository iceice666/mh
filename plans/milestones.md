# 里程碑

五個步驟依序做，每一步結束時都有一個能跑的東西。

## 1. Runtime 核心

`mh-core` 的 primitive、生命週期、事件和 `Runtime`，加上 CI 的依賴檢查和釘住的 Rust 版本。

規格：[runtime-core.md](runtime-core.md)、[contracts.md](contracts.md)、[architecture.md](architecture.md#repository-結構)

完成條件：

- [ ] 測試證明 effect 反向執行。
- [ ] 撤回一個 Service 會讓消費者退出，Service 回來後消費者自動重新啟動。
- [ ] `apply` 在中途失敗時，已經登記的 effect 全部被撤銷，暫存的 Service 沒有被別的插件看到。
- [ ] dispose 時 `spawn` 的 task 被取消；子 scope 可以單獨 dispose。
- [ ] `requires` 有循環時，啟動直接報錯。
- [ ] `apply` 進行中上游 Service 被撤回時，這次 `apply` 被撤銷，插件回到 Pending。
- [ ] 第二個插件 `provide` 同一個 contract 時收到錯誤。
- [ ] Handler 照優先權、名稱、註冊順序執行；攔截事件被拒絕後，後面的 handler 不執行；handler 出錯或逾時視為拒絕。
- [ ] `apply` 成功之前，`on` 登記的 handler 收不到事件。
- [ ] 子 scope 在 `activate` 之前，`on` 登記的 handler 收不到事件；父 scope 已經 Active 時也一樣。
- [ ] Dispose 時執行中的攔截 handler 被取消，`emit` 得到拒絕。
- [ ] Task 收到 cancellation token 後能在寬限時間內收尾，超過才被 abort。
- [ ] Dispose 超時的插件變成 Unclean 而且不能再啟用，其他插件照常 dispose。
- [ ] `Runtime` 能停用和重新啟用一個插件，並回報 Pending 的插件在等哪個 Service。
- [ ] 一個物件提供兩個 contract 時，洩漏檢查不誤報；消費者真的留下 `Arc` 時會警告。
- [ ] CI 檢查 [architecture.md](architecture.md#repository-結構) 的依賴規則；CI 和本機用同一個 `flake.nix` 的 dev shell。

## 2. Headless agent

agent 這一層的 contract、`agent-default`、`session-sqlite`、`llm-core` 和三個協定插件、`crates/siwc`、`auth-siwc`、`approval-default`、檔案和 shell 兩個 tool。

規格：[agent.md](agent.md)、[llm-auth.md](llm-auth.md)、[contracts.md](contracts.md)、[profiles.md](profiles.md)

完成條件：

- [ ] 從命令列送一個 prompt，agent 連續用多個 tool 完成任務。
- [ ] 三種協定各跑通一次有 tool call 的 turn；用 API key 和用 ChatGPT 登入各跑通一次。
- [ ] 在 turn 中途殺掉 process，重啟後同一個 session 能繼續對話，包括當時正在等核准的情況。

## 3. Remote

`rpc-server` 和 `rpc-client`，以及一個只有文字輸出的測試用 client。

規格：[remote.md](remote.md)、[llm-auth.md](llm-auth.md)

完成條件：

- [ ] Mac 上的 client 驅動 Linux 上的 agent。
- [ ] turn 進行中切斷網路再恢復，client 收到的事件沒有缺少也沒有重複。
- [ ] 重送同一個 `prompt` 不會開出第二個 turn，server 重啟後也一樣。
- [ ] 在本機登入後把憑證匯入 server，server 能用它送出請求。
- [ ] 重送同一份憑證記錄，不會蓋掉 server 已經 refresh 過的 token。

## 4. GUI

`ui-shell`、slot、`ui-chat`、`ui-sessions`、`ui-status`、`ui-auth`，以及 `contrib-core` 和 `UiFeed` 的遠端 stub。

規格：[ui.md](ui.md)、[remote.md](remote.md)、[llm-auth.md](llm-auth.md)、[profiles.md](profiles.md)

開工前先確認 [GUI 框架：gpui](ui.md#gui-框架gpui) 列的兩件事，再寫其餘的 UI 插件。

完成條件：

- [ ] `desktop` 和 `remote` 兩個 profile 用同一組 UI 插件，程式碼不用改。
- [ ] 在執行期卸載 `ui-status`，狀態列的項目消失，沒有殘留的 task。
- [ ] 斷線重連後，輸入到一半的文字還在。
- [ ] 同一個登入 Command 在 `desktop` 和 `remote` 都能完成登入；`remote` 登入後，本機沒有留下 token。
- [ ] Server 上的測試插件註冊的 Command 和 StatusItem 出現在 `remote`，Command 在 server 執行；斷線重連後內容仍然正確。

## 5. JS 插件

`js-host` 和給 JS 的 primitive。

規格：[plugins.md](plugins.md)、[contracts.md](contracts.md)

[Programmatic tool calling](plugins.md#programmatic-tool-calling)（`ptc-quickjs`）跟這一步一起做，另有自己的完成條件。

完成條件：

- [ ] 一個 TS 插件註冊 tool、監聽 `tool.before`、加一個 Command，在 `desktop` 和「`server` 加 `remote`」兩種組合都能用。
- [ ] 改檔案後插件自動重新載入，不用重啟 mh；新版有語法錯誤時舊版繼續跑。
- [ ] 寫成無窮迴圈、永遠不完成的 Promise、超過記憶體上限的三個插件都會被中止，mh 繼續運作。

## 之後

這五步之後才考慮：描述式 UI、TUI、WASM 插件、遠端的檔案和終端機、`#[service(remote)]` 巨集。
