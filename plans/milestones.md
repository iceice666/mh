# 里程碑

五個步驟依序做，每一步結束時都有一個能跑的東西。步驟 2 分成兩半。

## 開工前的實驗

有三個未知會回頭影響前面步驟的介面。各做一個用完就丟的小實驗，把結果寫回對應的 spec。

| 實驗 | 要回答的問題 | 會影響 | 什麼時候做 | 狀態 |
| --- | --- | --- | --- | --- |
| gpui 加 tokio | 主執行緒跑 gpui、背景跑 tokio 能正常啟動和結束嗎？視窗關掉後能再打開嗎？ | `mh-cli` 怎麼啟動 `Runtime`，見[執行緒](ui.md#執行緒) | 步驟 1 之前 | 做完了，見[結果](#gpui-加-tokio-的結果) |
| QuickJS 的上限 | 每個插件一條執行緒時，CPU 時限、記憶體上限和等待時限都擋得住嗎？中止之後執行緒收得乾淨嗎？ | `child` 和 `callback` 的語意，見[子 scope](runtime-core.md#子-scope) | 步驟 1 之前 | 做完了，見[結果](#quickjs-的上限的結果) |
| SIWC 搬憑證 | [要實測的事](llm-auth.md#要實測的事)列的三件事 | `AuthService` 的形狀 | 步驟 2b 一開始 | 還沒做 |

### gpui 加 tokio 的結果

2026-12-29 在 Linux 的 Wayland 上做，用 gpui 0.3.0 和 tokio 1，debug build。macOS、Windows 和 X11 沒有測。

做法：`main` 先在背景啟動 tokio，再在主執行緒跑 gpui。Tokio 上的一個 task 代替 mh 的 runtime，只透過 `UiThread` 碰主執行緒。它開一個視窗，把 200 段文字串流進 view，關掉視窗，確認 app 迴圈還在，再開一個視窗，等這個視窗從 UI 那邊被關掉，最後結束。18 項檢查全過。

| 問題 | 結果 |
| --- | --- |
| 能正常啟動嗎 | 能。從 tokio 送一件工作到主執行緒再拿回結果，中位數不到 0.1 毫秒 |
| 視窗關掉後能再打開嗎 | 能，但要把 gpui 的結束方式設成 `QuitMode::Explicit`。照預設值，Linux 上最後一個視窗關掉 25 毫秒後 app 迴圈就結束 |
| 使用者關視窗時通知得到嗎 | 能。Compositor 發出關閉請求後，gpui 回報視窗已關，通知送到了 tokio 那邊 |
| 能正常結束嗎 | 能。要求結束後 15 毫秒內啟動函式回傳，tokio 接著正常停止 |
| View 什麼時候釋放 | 關視窗的呼叫回傳時還沒有。gpui 在那一輪更新結束時才釋放 view；釋放通知執行時 view 還握著它的 `Arc`，通知回傳後才放掉 |
| View 開的 task | 存在 view 欄位裡的 `Task` 跟著 view 一起被取消 |

另外有四件 spec 原本沒有寫到的事：

- gpui 0.3.0 的平台後端在另一個 crate `gpui_platform`，app 要從它建立。
- `open_window` 是非同步的，回傳一個 `Task`。
- App 迴圈結束時，gpui 不執行也不丟掉還排著的工作。只等回覆的呼叫者會永遠等下去。
- gpui 預設一啟動就連顯示伺服器，連不上時的反應有兩種，都不是 mh 要的。環境裡沒有顯示伺服器時它不報錯，而是改成 headless：視窗照樣開得起來，view 也照常收到資料，只是不會顯示。環境指到一個連不上的顯示伺服器時（socket 不存在，或載入不了 Wayland 的函式庫），它在主執行緒 panic，process 結束。

所以另外試了先以 headless 啟動、之後才用 `App::request_windowing` 連上顯示伺服器的做法：

- 正常的環境下，連上、開視窗、關視窗、切回 headless、再連上、再開視窗，21 項檢查全過。
- 上面三種連不上的情況都變成 `request_windowing` 回傳的錯誤，訊息指出原因，app 迴圈繼續跑。

macOS 沒有實測。gpui 0.3.0 的原始碼顯示它在 macOS 上的結束是 `[NSApp terminate:]`，process 直接結束，啟動函式不會回傳；headless 和有視窗在 macOS 上對應的是有沒有 Dock 圖示。

這些結果寫進了[執行緒](ui.md#執行緒)和 [GUI 框架：gpui](ui.md#gui-框架gpui)。

### QuickJS 的上限的結果

2026-12-29 在 Linux 上做，用 rquickjs 0.15.0（QuickJS-NG 0.18.0），release build。

做法：一個簡化的 `js-host`。每個插件一條執行緒和一個 runtime，host 在 tokio 上，兩邊用 channel 傳訊息。執行緒一次處理一則訊息：進 JS，把 job queue 跑完，再等下一則。記憶體上限是 64 MB；為了讓測試跑得快，CPU 時限用 250 毫秒，等待時限用 400 毫秒。時限量的是牆上時間。

CPU 時限，純 JS 擋得住，內建函式擋不住：

- 純 JS 的無窮迴圈在時限後 3 毫秒內被中斷，JS 接不住。直接寫的迴圈、包在 `try/catch/finally` 裡的、無窮的 microtask 鏈、模組載入時的迴圈都一樣。執行緒自己結束。
- 分成很多段的工作不算超過。12 段各 60 毫秒的計時器工作，加起來 730 毫秒，沒有被中止。
- 中斷不是一定接不住。迴圈在 `new Promise` 的 executor 裡時，中斷變成一個普通的 rejection，後面的 JS 繼續執行。
- QuickJS 每 10000 次分支或函式呼叫才問一次 interrupt handler。這個數字是 `quickjs.c` 裡的常數 `JS_INTERRUPT_COUNTER_INIT`，執行期不能改。迴圈的每一輪都花在內建函式裡時，中斷要等大約 5000 輪：

  | 迴圈每一輪做的事 | 每輪的時間 | 中斷晚多久 |
  | --- | --- | --- |
  | 沒有 | — | 1 毫秒 |
  | `JSON.stringify` 100 個物件 | 0.1 毫秒 | 0.4 秒 |
  | `JSON.stringify` 1000 個物件 | 1 毫秒 | 3 秒 |
  | `JSON.stringify` 8000 到 10000 個物件 | 8 到 10 毫秒 | 20 到 60 秒 |

- 單一次內建函式呼叫完全不能中斷。64 MB 以內最久的幾種大約 1 秒：排序 700 萬個元素的 `Float64Array`、把 52 萬 bit 的 BigInt 轉成字串、對 800 萬個字元的字串做 `replaceAll`。測過的 17 種操作裡，會被中斷的只有 JS 迴圈、regex 和帶 JS 比較函式的排序。
- 把那個常數改成 100 重新編譯之後，每輪 10 毫秒的迴圈在時限後 0.4 秒被中斷，空迴圈慢 3.5%。

記憶體上限，用量擋得住，但要另外通知 host：

- `JS_SetMemoryLimit` 擋得住用量，process 的 RSS 最高 70 MB。但 host 不會知道，JS 看到什麼也不固定：被拒絕的配置大時是接不住的 `InternalError`，小時是接得住的 `null`。8 個測試插件裡有 4 到 6 個撞到上限後繼續執行。
- 改用自己計數的 allocator（`Runtime::new_with_alloc`），超過時拒絕配置並立一個旗標：8 種情況都在 0.3 秒內以超過記憶體上限中止。
- 存活的資料超過上限的三分之二左右時，本來可以回收的循環垃圾也會撞到上限，因為 QuickJS 的 GC 門檻是存活量的 1.5 倍。64 MB 的上限下，存活 30 MB 沒事，存活 45 MB 就失敗。
- 中止之後記憶體還給系統。握著 48 MB 時 RSS 是 54 MB，中止後 6 MB。

等待時限擋得住：

- 回傳永遠不完成的 Promise 的呼叫在時限到時逾時，誤差 5 毫秒以內。`apply` 和 top-level `await` 也一樣。插件之後照常可用。
- 等 tool 呼叫的時間可以不算。等一個 1200 毫秒的 tool 之後正常回傳的呼叫沒有逾時；tool 回來後再等一個永遠不完成的 Promise，在 1600 毫秒逾時。
- 被放棄的呼叫不佔記憶體。例外是它還在等一個沒回來的 host 呼叫，那樣每筆佔 1.7 KB，直到插件卸載。

執行緒的收尾，通常乾淨，有三個例外：

- 閒置的和在純 JS 迴圈裡的插件，中止後執行緒在 5 毫秒內結束，等著它的呼叫立刻得到錯誤。600 個插件用四種方式開了又關，執行緒數沒有增加，RSS 停在 14 MB。
- 例外一：卡在內建函式迴圈裡的執行緒要等引擎下一次問 handler 才結束，也就是上表的 20 到 60 秒。OS 執行緒不能從外面結束。Host 加上自己的 watchdog 之後，呼叫者在時限加寬限時間時就得到錯誤，不用等執行緒。
- 例外二：runtime 被 drop 時 Rust 這邊還握著 JS 的值，QuickJS 會 `abort` 整個 process，release build 也一樣。握著的可以是一個 `Persistent`，也可以是 host function 的狀態裡存的 JS 函式。
- 例外三：執行緒的堆疊不比 QuickJS 的堆疊上限大，或把上限關掉時，深遞迴讓整個 process 堆疊溢位。預設的組合沒有這個問題：19 種深遞迴和很深的內建呼叫都沒有讓 process 結束，堆疊用完時 JS 拿到的是接得住的 `RangeError`。
- Host function 裡的 Rust panic 只結束那條插件執行緒，JS 的 `try/catch` 接不住它。
- 各插件互不影響。旁邊有 4 個插件在跑無窮迴圈時，另一個插件的呼叫延遲跟單獨跑時一樣。

rquickjs 自己的 `AsyncRuntime` 也試過，它讓 future 和 Promise 互轉，同樣守得住 CPU 時限和等待時限。

`callback` 和 `child` 的語意都不用改。取消一個執行中的呼叫是 host 這邊丟掉等回覆的 future，不需要 JS 配合。要改的是 `js-host` 怎麼把關上限、怎麼收它的執行緒，寫進了 [JS 插件](plugins.md#js-插件)和[子 scope](runtime-core.md#子-scope)。

## 1. Runtime 核心

`mh-core` 的 primitive、生命週期、事件和 `Runtime`，加上 CI 的依賴檢查和釘住的 Rust 版本。

規格：[runtime-core.md](runtime-core.md)、[contracts.md](contracts.md)、[architecture.md](architecture.md#repository-結構)

完成條件：

- [x] 測試證明 effect 反向執行。
- [x] 撤回一個 Service 會讓消費者退出，Service 回來後消費者自動重新啟動。
- [x] 提供者在等消費者 dispose 的期間，已經回到 Pending 的消費者不會被重新啟動。
- [x] `apply` 在中途失敗時，已經登記的 effect 全部被撤銷，暫存的 Service 沒有被別的插件看到。
- [x] dispose 時 `spawn` 的 task 被取消；子 scope 可以單獨 dispose。
- [x] `requires` 有循環時，啟動直接報錯。
- [x] `apply` 進行中上游 Service 被撤回時，這次 `apply` 被撤銷，插件回到 Pending。
- [x] 兩個插件宣告同一個 `provides` 時，`start` 報錯；`provide` 或 `require` 沒宣告的 key 回傳錯誤；`apply` 成功卻少了宣告的 Service 時進入 Failed。
- [x] 子 scope 呼叫 `provide` 回傳錯誤。
- [x] Handler 照優先權、名稱、註冊順序執行；攔截事件被拒絕後，後面的 handler 不執行；handler 出錯或逾時視為拒絕。
- [x] `emit` 被拒絕時，`Rejected` 的原因分得出 handler 拒絕、出錯、逾時、scope 結束四種。
- [x] 通知事件的 handler 超過預設時限時只記 log，後面的 handler 照常執行。
- [x] `apply` 成功之前，`on` 登記的 handler 收不到事件。
- [x] 子 scope 在 `activate` 之前，`on` 登記的 handler 收不到事件；父 scope 已經 Active 時也一樣。
- [x] `emit` 進行中才生效的 handler 不會被這次 `emit` 呼叫；handler 裡再 `emit` 同一種事件不會卡死。
- [x] Dispose 時執行中的攔截 handler 被取消，`emit` 得到拒絕。
- [x] Dispose 時別的插件正在執行的 `Callback` 被取消並得到錯誤；之後的呼叫直接回傳錯誤。
- [x] Task 收到 cancellation token 後能在寬限時間內收尾，超過才被 abort。
- [x] Dispose 超時的插件變成 Unclean 而且不能再啟用，其他插件照常 dispose。
- [x] Dispose 超時時，後面的 effect 仍然執行，Service 仍然被釋放，消費者停在 Pending。
- [x] `apply`、handler、task、callback、effect 裡的 panic 都不會讓 runtime 結束。
- [x] `Runtime` 能停用和重新啟用一個插件，並回報 Pending 的插件在等哪個 Service；`start`、`enable`、`disable` 回傳時沒有插件在 Applying 或 Disposing。
- [x] 一個物件提供兩個 contract 時，洩漏檢查不誤報；消費者真的留下 `Arc` 時會警告。
- [x] CI 檢查 [architecture.md](architecture.md#repository-結構) 的依賴規則；CI 和本機用同一個 `flake.nix` 的 dev shell。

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
- [ ] 沒有顯示伺服器、或環境指到一個連不上的顯示伺服器時啟動 `desktop`，`ui-shell` 進入 Failed 並指出原因；process 沒有 panic，也沒有開出看不到的視窗。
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
- [ ] 迴圈的每一輪都花在內建函式裡的插件（例如不停 `JSON.stringify` 一個大物件），它的呼叫在 CPU 時限加寬限時間內得到錯誤；它的執行緒還沒結束時，改過的檔案照樣能重新載入。
- [ ] JS 插件卸載時，它正在執行的 tool `run` 被取消，agent loop 得到錯誤。
- [ ] JS 寫的 tool 能用呼叫 context 去呼叫 `tool-shell`，而且會出現核准請求。
- [ ] Manifest 的 `api` 是 `js-host` 不支援的版本時，載入失敗並指出兩邊的版本。

## 之後

這五步之後才考慮：描述式 UI、TUI、WASM 插件、遠端的檔案和終端機、`#[service(remote)]` 巨集、插件自己宣告的 slot、父 turn 結束後還能繼續對話的子 agent。
