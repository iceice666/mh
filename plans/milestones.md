# 里程碑

五個步驟依序做，每一步結束時都有一個能跑的東西。步驟 2 分成兩半。

## 開工前的實驗

有三個未知會回頭影響前面步驟的介面。各做一個用完就丟的小實驗，把結果寫回對應的 spec。

| 實驗 | 要回答的問題 | 會影響 | 什麼時候做 |
| --- | --- | --- | --- |
| gpui 加 tokio | 主執行緒跑 gpui、背景跑 tokio 能正常啟動和結束嗎？視窗關掉後能再打開嗎？ | `mh-cli` 怎麼啟動 `Runtime`，見[執行緒](ui.md#執行緒) | 步驟 1 之前 |
| QuickJS 的上限 | 每個插件一條執行緒時，CPU 時限、記憶體上限和等待時限都擋得住嗎？中止之後執行緒收得乾淨嗎？ | `child` 和 `callback` 的語意，見[子 scope](runtime-core.md#子-scope) | 步驟 1 之前 |
| SIWC 搬憑證 | [要實測的事](llm-auth.md#要實測的事)列的三件事 | `AuthService` 的形狀 | 步驟 2b 一開始 |

## 1. Runtime 核心

`mh-core` 的 primitive、生命週期、事件和 `Runtime`，加上 CI 的依賴檢查和釘住的 Rust 版本。

規格：[runtime-core.md](runtime-core.md)、[contracts.md](contracts.md)、[architecture.md](architecture.md#repository-結構)

完成條件：

- [ ] 測試證明 effect 反向執行。
- [ ] 撤回一個 Service 會讓消費者退出，Service 回來後消費者自動重新啟動。
- [ ] 提供者在等消費者 dispose 的期間，已經回到 Pending 的消費者不會被重新啟動。
- [ ] `apply` 在中途失敗時，已經登記的 effect 全部被撤銷，暫存的 Service 沒有被別的插件看到。
- [ ] dispose 時 `spawn` 的 task 被取消；子 scope 可以單獨 dispose。
- [ ] `requires` 有循環時，啟動直接報錯。
- [ ] `apply` 進行中上游 Service 被撤回時，這次 `apply` 被撤銷，插件回到 Pending。
- [ ] 兩個插件宣告同一個 `provides` 時，`start` 報錯；`provide` 或 `require` 沒宣告的 key 回傳錯誤；`apply` 成功卻少了宣告的 Service 時進入 Failed。
- [ ] 子 scope 呼叫 `provide` 回傳錯誤。
- [ ] Handler 照優先權、名稱、註冊順序執行；攔截事件被拒絕後，後面的 handler 不執行；handler 出錯或逾時視為拒絕。
- [ ] `emit` 被拒絕時，`Rejected` 的原因分得出 handler 拒絕、出錯、逾時、scope 結束四種。
- [ ] 通知事件的 handler 超過預設時限時只記 log，後面的 handler 照常執行。
- [ ] `apply` 成功之前，`on` 登記的 handler 收不到事件。
- [ ] 子 scope 在 `activate` 之前，`on` 登記的 handler 收不到事件；父 scope 已經 Active 時也一樣。
- [ ] `emit` 進行中才生效的 handler 不會被這次 `emit` 呼叫；handler 裡再 `emit` 同一種事件不會卡死。
- [ ] Dispose 時執行中的攔截 handler 被取消，`emit` 得到拒絕。
- [ ] Dispose 時別的插件正在執行的 `Callback` 被取消並得到錯誤；之後的呼叫直接回傳錯誤。
- [ ] Task 收到 cancellation token 後能在寬限時間內收尾，超過才被 abort。
- [ ] Dispose 超時的插件變成 Unclean 而且不能再啟用，其他插件照常 dispose。
- [ ] Dispose 超時時，後面的 effect 仍然執行，Service 仍然被釋放，消費者停在 Pending。
- [ ] `apply`、handler、task、callback、effect 裡的 panic 都不會讓 runtime 結束。
- [ ] `Runtime` 能停用和重新啟用一個插件，並回報 Pending 的插件在等哪個 Service；`start`、`enable`、`disable` 回傳時沒有插件在 Applying 或 Disposing。
- [ ] 一個物件提供兩個 contract 時，洩漏檢查不誤報；消費者真的留下 `Arc` 時會警告。
- [ ] CI 檢查 [architecture.md](architecture.md#repository-結構) 的依賴規則；CI 和本機用同一個 `flake.nix` 的 dev shell。

## 2. Headless agent

Agent 這一層的 contract 和插件，從命令列操作。先用最少的東西走通一個 turn，再補齊其餘的。

規格：[agent.md](agent.md)、[llm-auth.md](llm-auth.md)、[contracts.md](contracts.md)、[profiles.md](profiles.md)

### 2a. 最小路徑

一種協定、API key、檔案 tool。這一半還沒有核准插件，所以有副作用的 tool 都會被拒絕。

範圍：`mh-profile`、`mh-cli`、`cli-run`、agent 這一層的 contract、`tools-core`、`tool-fs`、`session-sqlite`、`llm-core`、`llm-openai-responses`、`agent-default`。

完成條件：

- [ ] 從命令列送一個 prompt，agent 用 API key 連續用多個唯讀的檔案 tool 完成任務。
- [ ] 寫檔的 tool 因為沒有核准插件而被拒絕，模型收到錯誤的 `ToolResult`，turn 繼續。
- [ ] [呼叫語意](agent.md#呼叫語意)表的每一列都有測試。`respond` 那一列用一個直接呼叫 `Approvals::request` 的測試插件。
- [ ] 取消進行中的 turn 之後，log 符合[不變式](agent.md#log-的不變式)，同一個 session 能繼續對話。
- [ ] 第二個 process 用同一個資料目錄啟動時，因為拿不到鎖而失敗，第一個不受影響。
- [ ] `tool-fs` 拒絕 `cwd` 以外的路徑、經過 symlink 離開 `cwd` 的路徑，以及 mh 自己的目錄。
- [ ] 超過上限的 tool 輸出被截斷，模型能用 `read_output` 讀回其餘的部分。
- [ ] 使用者的 profile 能用 `extends` 疊在內建的上面；清單裡有兩個插件提供同一個 Service 時啟動失敗。

### 2b. 補齊

其餘兩種協定、登入、shell 和核准、crash 補救。開工先做 [SIWC 的實驗](#開工前的實驗)。

範圍：`llm-openai-chat`、`llm-anthropic-messages`、`crates/siwc`、`auth-siwc`、`cli-auth`、`tool-shell`、`approval-default`。

完成條件：

- [ ] 三種協定各跑通一次有 tool call 的 turn；用 API key 和用 ChatGPT 登入各跑通一次。
- [ ] Shell tool 和寫檔的 tool 在命令列出現核准提示，核准後執行；stdin 不是 TTY 時被拒絕。
- [ ] 核准之後又被別的 handler 改寫的呼叫不會執行。
- [ ] 核准插件在等使用者回答時被卸載，turn 以失敗結束，模型沒有收到「被拒絕」的結果。
- [ ] 在 turn 中途殺掉 process，重啟後同一個 session 能繼續對話，包括當時正在等核准的情況。
- [ ] 切換 provider 或模型之後，舊的推理區塊沒有被送出。
- [ ] 模型呼叫重試時，client 不會看到重複的文字。
- [ ] 方案額度用完時，turn 以失敗結束，不重試。

## 3. Remote

`rpc-server` 和 `rpc-client`。文字 client 不用另外寫，就是 `mh run --profile remote`。

規格：[remote.md](remote.md)、[llm-auth.md](llm-auth.md)

完成條件：

- [ ] Mac 上的 client 驅動 Linux 上的 agent。
- [ ] turn 進行中切斷網路再恢復，client 收到的 durable 事件沒有缺少也沒有重複，進行中那則回覆的文字靠快照補齊。
- [ ] 重送同一個 `prompt` 不會開出第二個 turn，server 重啟後也一樣。
- [ ] 重送同一個 `create_session` 不會多出一個 session。
- [ ] 斷線和重連時，`rpc-client` 發出[連線狀態](remote.md#連線狀態)的事件。
- [ ] Server 沒有匯出的 Service，client 呼叫時得到 `not_exported`。
- [ ] 在本機登入後把憑證匯入 server，server 能用它送出請求。
- [ ] 重送同一份憑證記錄，不會蓋掉 server 已經 refresh 過的 token。
- [ ] Host id 不是 server 的憑證記錄，匯入時被拒絕。

## 4. GUI

`ui-shell`、slot、`ui-chat`、`ui-sessions`、`ui-status`、`ui-auth`，以及 `contrib-core`、`host-admin` 和 `UiFeed` 的遠端 stub。

規格：[ui.md](ui.md)、[remote.md](remote.md)、[llm-auth.md](llm-auth.md)、[profiles.md](profiles.md)

開工前先確認 [GUI 框架：gpui](ui.md#gui-框架gpui) 列的幾件事，再寫其餘的 UI 插件。

完成條件：

- [ ] `desktop` 和 `remote` 兩個 profile 用同一組 UI 插件，程式碼不用改。
- [ ] 在 `desktop` 用 `host-admin` 的 Command 停用 `ui-status`，狀態列的項目消失，沒有殘留的 task；再啟用後項目回來。
- [ ] 測試直接用 `Runtime` 停用再啟用 `ui-shell`，視窗重新打開，process 沒有結束。
- [ ] 斷線重連後，輸入到一半的文字還在；斷線期間狀態列顯示重連中。
- [ ] 另一個 client 開了新的 session 後，session 清單不用重新整理就會出現。
- [ ] 同一個登入 Command 在 `desktop` 和 `remote` 都能完成登入；`remote` 登入後，本機沒有留下 token。
- [ ] Server 上的測試插件註冊的 Command 和 StatusItem 出現在 `remote`，Command 在 server 執行；斷線重連後內容仍然正確。

## 5. JS 插件

`js-host` 和給 JS 的 primitive。

規格：[plugins.md](plugins.md)、[contracts.md](contracts.md)

[Programmatic tool calling](plugins.md#programmatic-tool-calling)（`ptc-quickjs`）跟這一步一起做，另有自己的完成條件。

完成條件：

- [ ] 一個 TS 插件註冊 tool、監聽 `tool.before`、加一個 Command，在 `desktop` 和「`server` 加 `remote`」兩種組合都能用。
- [ ] 改檔案後插件自動重新載入，不用重啟 mh；新版有語法錯誤時舊版繼續跑。
- [ ] 寫成無窮迴圈和超過記憶體上限的插件會被中止；`apply`、handler 或 tool 的 `run` 回傳永遠不完成的 Promise 時，那一次呼叫逾時。三種情況下 mh 都繼續運作。
- [ ] JS 插件卸載時，它正在執行的 tool `run` 被取消，agent loop 得到錯誤。
- [ ] JS 寫的 tool 能用呼叫 context 去呼叫 `tool-shell`，而且會出現核准請求。
- [ ] Manifest 的 `api` 是 `js-host` 不支援的版本時，載入失敗並指出兩邊的版本。

## 之後

這五步之後才考慮：描述式 UI、TUI、WASM 插件、遠端的檔案和終端機、`#[service(remote)]` 巨集、插件自己宣告的 slot、父 turn 結束後還能繼續對話的子 agent。
