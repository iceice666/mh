# 里程碑

步驟依序做，每一步結束時都有一個能跑的東西。步驟 2 分成兩半。

前五步是第一版，都做完了。步驟 6 到 8 把視窗補到跟主流的 coding agent 桌面 app 對齊，是 [2026-12-30 重新設計 GUI](decisions.md#2026-12-30-重新設計-gui-之後)之後排的，2026-12-31 也做完了。

## 開工前的實驗

有幾個未知會回頭影響前面步驟的介面。各做一個用完就丟的小實驗，把結果寫回對應的 spec。程式在 `probes/`。

| 實驗 | 要回答的問題 | 會影響 | 什麼時候做 | 狀態 |
| --- | --- | --- | --- | --- |
| gpui 加 tokio | 主執行緒跑 gpui、背景跑 tokio 能正常啟動和結束嗎？視窗關掉後能再打開嗎？ | `mh-cli` 怎麼啟動 `Runtime`，見[執行緒](ui.md#執行緒) | 步驟 1 之前 | 做完了，見[結果](#gpui-加-tokio-的結果) |
| QuickJS 的上限 | 每個插件一條執行緒時，CPU 時限、記憶體上限和等待時限都擋得住嗎？中止之後執行緒收得乾淨嗎？ | `child` 和 `callback` 的語意，見[子 scope](runtime-core.md#子-scope) | 步驟 1 之前 | 做完了，見[結果](#quickjs-的上限的結果) |
| SQLite 的事件 log 和檔案鎖 | 從 tokio 怎麼寫？Process 被 kill 之後批次還完整嗎？鎖說得出持有者的 pid 嗎？Crash 之後會放掉嗎？ | `SessionStore` 的形狀，見 [Log 的不變式](agent.md#log-的不變式)；[資料目錄的鎖](profiles.md#檔案位置) | 步驟 2a 之前 | 做完了，見[結果](#sqlite-的事件-log-和檔案鎖的結果) |
| 路徑限制 | 「先解析 symlink 再比對」擋得住哪些離開 `cwd` 的方法？ | `tool-fs` 怎麼打開檔案，見[預設的 agent loop](agent.md#預設的-agent-loop) | 步驟 2a 之前 | 做完了，見[結果](#路徑限制的結果) |
| Profile 的錯誤位置 | 設定型別由插件自己定義、又有 `extends` 時，錯誤還指得出檔案和行號嗎？ | `mh-profile` 交給插件建構函式的型別，見 [profiles.md](profiles.md) | 步驟 2a 之前 | 做完了，見[結果](#profile-的錯誤位置的結果) |
| HTTP 和 SSE | reqwest 在 dev shell 裡編得起來嗎？丟掉回應就能取消嗎？逾時怎麼設？ | 三個協定插件，見 [LLM provider](llm-auth.md#llm-provider) | 步驟 2a 之前 | 做完了，見[結果](#http-和-sse-的結果)和 [gateway 的模型清單](#gateway-的模型清單) |
| Responses 的真實串流 | 事件的形狀、tool call、推理區塊、用量、串流中途的錯誤 | `Llm` 的訊息和串流型別 | 寫 `contracts/llm` 之前 | 透過 OpenCode Go 和方案額度做完了，見[結果](#responses-的真實串流的結果)；用 OpenAI 的 API key 還沒測 |
| Chat Completions 和 Messages 的真實串流 | 推理要怎麼送回去？歷史被改過時會怎樣？各種錯誤長什麼樣子？模型會沉默多久？ | `Llm` 的訊息和串流型別；`context.build` 能改什麼 | 寫 `contracts/llm` 之前 | 透過 OpenCode Go 做完了，見[結果](#chat-completions-和-messages-的真實串流的結果)；直接連廠商還沒測 |
| SIWC 搬憑證 | [要實測的事](llm-auth.md#要實測的事)列的三件事 | `AuthService` 的形狀 | 步驟 2b 一開始 | 三件事都成立，見[結果](#siwc-的結果)；真的換機器還沒測 |
| 系統通知 | 沒有打包成 app 的 binary 在 macOS 上發得出通知嗎？Linux 上沒有通知服務時會怎樣？點了通知能把視窗帶到前面嗎？ | `UiShell::alert`，見[系統通知](ui.md#系統通知) | 步驟 6 之前 | 前兩個問題有答案，後來改成打包成 app 再發，點了會回到 mh，見[結果](#系統通知的結果)；Linux 上有通知服務時還沒有測 |
| 推理的強度和摘要 | 三種協定各用什麼參數設強度？摘要在串流裡是哪些事件？方案額度收不收這些參數？清單說不能中途改強度的模型，改了會怎樣？ | `LlmRequest` 和 `LlmEvent`，見[推理的強度和顯示](llm-auth.md#推理的強度和顯示) | 步驟 6 之前 | 透過 OpenCode Go 做完了，見[結果](#推理的強度和摘要的結果)；方案額度這次沒有重測 |
| 終端機的元件 | `alacritty_terminal` 解析、gpui 畫，全螢幕的程式畫得對嗎？大量輸出時 frame time 多少？輸入法和滑鼠能用嗎？ | `ui-terminal` 和 `TerminalService` 的串流，見 [TerminalService](workspace.md#terminalservice) | 步驟 7 之前 | 做完了，見[結果](#終端機的元件的結果)；輸入法沒有測，只在 macOS 上做過 |
| 影子 git 目錄的快照 | 大的 repo 第一次要多久，之後每次要多久？`.gitignore` 和全域的排除規則有沒有照做？使用者的 `.git` 和 index 真的沒被動到嗎？不是 repo 的目錄能用嗎？ | 「上一個 turn」的 diff 和步驟 8 的還原，見[快照](workspace.md#快照) | 步驟 7 之前 | 做完了，見[結果](#影子-git-目錄的快照的結果)；只在 macOS 上量過 |
| 圖片輸入 | 三種協定各怎麼送圖片？經過 gateway 轉換的模型收得到嗎？方案額度收嗎？ | `UserInput` 和 `Message` 的形狀，見[圖片](agent.md#圖片) | 步驟 8 之前 | 透過 OpenCode Go 做完了，見[結果](#圖片輸入的結果)；方案額度沒有測 |

### gpui 加 tokio 的結果

2026-12-29 在 Linux 的 Wayland 上做，用 gpui 0.3.0 和 tokio 1，debug build。2026-12-30 在 macOS 上跑同一個程式，結果相同，只有一項檢查不適用：它看的是 Linux 的環境變數。Windows 和 X11 沒有測。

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

在 macOS 上，gpui 0.3.0 用 `[NSApp terminate:]` 結束：process 直接以 0 結束，啟動函式不會回傳。Headless 和有視窗在 macOS 上對應的是有沒有 Dock 圖示。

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

### SQLite 的事件 log 和檔案鎖的結果

2026-12-30 在 Linux 的 btrfs 和 NVMe 上做，用 rusqlite 0.44.0 的 `bundled`（SQLite 3.55.0），release build。只測了 kill process，沒有測斷電。

做法：一個簡化的 `session-sqlite`。一張 append-only 的表，主鍵是 session 加 `seq`。一批事件在一個交易裡寫入，`seq` 在交易裡取。程式另外啟動自己的副本，當作第二個 process 和被 kill 的對象。19 項檢查全過。

| 問題 | 結果 |
| --- | --- |
| 在 dev shell 裡編得起來嗎 | 能，不用加東西。`bundled` 用 dev shell 的 C compiler 編 SQLite |
| 一次 commit 多久 | 兩筆 1 KB 的事件：WAL 加 `synchronous=FULL` 中位數 0.6 毫秒，`NORMAL` 0.04 毫秒，不用 WAL 2.2 毫秒。一筆 4 MB 的事件 20 毫秒 |
| 從 tokio 怎麼寫 | 一條專用的寫入執行緒，或每次用 `spawn_blocking`，都不拖慢 async 執行緒。直接在 async 執行緒上寫 4 MB 的事件時，同一條執行緒上的 timer 最多晚 47 毫秒 |
| 多個 session 同時寫 | 8 個 session、128 個 task，每秒 1500 次 commit，每個 session 的 `seq` 都是 1 到 n |
| 呼叫者中途被取消 | 批次不是全在就是全不在，`seq` 沒有洞。但 400 次被取消的寫入裡有 58 次還是寫進去了，所以呼叫者被取消不代表沒寫 |
| `kill -9` | 六種設定各 kill 25 次。回報過成功的批次都在，沒有寫到一半的批次，資料庫沒有壞。重新打開最久 0.2 秒 |
| 從游標訂閱 | 先接上寫入端的通知、再讀資料庫：120 個訂閱者都沒有漏也沒有重複。順序反過來：66 個漏了事件。通知的 buffer 滿了時，從資料庫補讀就接得上 |

檔案鎖用的是 `std::fs::File::try_lock`，也就是 `flock`，鎖在一個獨立的檔案上，檔案裡寫持有者的 pid：

- 第二個 process 在 30 微秒內失敗，讀得到持有者的 pid。
- 持有者被 `kill -9` 之後鎖立刻放掉。檔案裡還留著舊的 pid，但不影響下一個人拿鎖。
- 持有者啟動的命令不會繼承這把鎖。持有者死了、它啟動的 `sleep` 還在跑時，鎖已經可以拿。`tool-shell` 就是這樣啟動命令的。
- 兩個 process 同時啟動時，輸的那個讀到的 pid 常常是錯的。贏的那個拿到鎖之後才寫 pid，輸的馬上讀檔，400 次裡有 382 次讀到上一個持有者的 pid 或空的內容。等 20 毫秒再讀，400 次都對。
- SQLite 自己的 `locking_mode=EXCLUSIVE` 不適合當這把鎖。第二個 process 連唯讀都打不開，說不出持有者是誰，而且 rusqlite 預設先等 5 秒才回報失敗。

同一天在 macOS 26 的 APFS 上重跑，19 項檢查也全過。Kill 之後批次都完整，鎖的行為跟 Linux 一樣。不同的地方：

- WAL 加 `synchronous=FULL` 的 commit 中位數只有 0.06 毫秒，因為 macOS 的 `fsync` 不要求硬碟把自己的 cache 寫下去。打開 `PRAGMA fullfsync` 之後是 3.9 毫秒，這才跟 Linux 上的保證相同。
- 8 個 session 同時寫時每秒 22000 次 commit，沒有開 `fullfsync`。
- 兩個 process 同時啟動時，400 次裡有 173 次讀到錯的 pid。等 20 毫秒再讀一樣都對。

`SessionStore` 要有的形狀：寫入是 async 的，一次收一批；通知由寫入端照 commit 的順序發出。寫進了 [Log 的不變式](agent.md#log-的不變式)和[檔案位置](profiles.md#檔案位置)。

### 路徑限制的結果

2026-12-30 在 Linux 上做，release build。下表是 Linux 的數字，macOS 的在[後面](#路徑限制在-macos-上的結果)。

做法：建一棵有各種連結的目錄樹，讓五種做法各處理 37 個讀寫請求，再檢查 `cwd` 外面和 mh 自己的目錄有沒有被碰到。另外讓一條執行緒不停把一個目錄換成 symlink 再換回來，看檢查和打開之間有沒有空隙，每種情況跑 2 秒。11 項檢查全過。

| 做法 | 37 個請求 | 目錄被換成指到外面的 symlink | 換成指到 `cwd` 底下 mh 目錄的 symlink |
| --- | --- | --- | --- |
| A. 解析後比對，再打開原本的路徑 | 寫入一個指到外面、目標還不存在的 symlink 時，在外面建了檔；讀 FIFO 時卡住 | 116 萬次讀取漏了 262 次 | 漏 1469 次 |
| B. 解析後比對，打開解析出來的路徑，最後一段不跟 symlink | 全對 | 讀取漏 71 次；13 萬次寫入漏 4627 次 | 漏 846 次 |
| C. 只用 cap-std 4.0.3 | 拒絕了兩種該放行的：指回 `cwd` 裡面的絕對路徑 symlink、經過別名寫的絕對路徑 | 0 | 漏 15928 次 |
| D. 解析後比對，再用 cap-std 打開 | 全對 | 0 | 漏 18607 次 |
| E. 解析後比對，再用 `openat2` 打開，路上不准有 symlink | 全對 | 0 | 0 |

- cap-std 只保證不離開 `cwd`。mh 自己的目錄在 `cwd` 底下時，它不知道那裡不能進去。
- E 的道理：解析出來的路徑裡不該有 symlink，打開時看到一個，就是檢查之後才被放進去的。
- `cwd` 要在一開始解析一次。照原樣留著的話，`cwd` 本身經過 symlink 時所有請求都被拒絕，例如 macOS 的 `/tmp`。
- 比對要一段一段比，不能比字串。`proj-evil` 的字串開頭是 `proj`。
- 寫新檔時路徑的尾巴還不存在。做法是解析存在的那一段，再接上剩下的名稱；剩下的部分有 `..`、或路上有一個指到不存在目標的 symlink，就拒絕。
- 只收一般檔案。E 用 `O_NONBLOCK` 打開，再從開好的檔案讀型別，所以 FIFO 不會卡住，型別也不會在檢查之後被換掉。
- Hardlink 五種做法都擋不住。`cwd` 裡一個指到外面檔案的 hardlink 讀得到也寫得到，從路徑看不出來。
- 五種做法每讀一次檔都是 3 微秒左右。
- `openat2` 要 Linux 5.6 以上。rustix 有包好的函式，不用寫 unsafe。macOS 對應的是 `openat` 加 `O_NOFOLLOW_ANY`。

寫進了[預設的 agent loop](agent.md#預設的-agent-loop)。

#### 路徑限制在 macOS 上的結果

2026-12-30 在 macOS 26 的 APFS 上做，不分大小寫的那一種。E 改用 `openat` 加 `O_NOFOLLOW_ANY`，20 項檢查全過。

- 37 個請求的結果跟 Linux 相同，E 全對。目錄被換成 symlink 時 E 三種情況都是 0 次漏出。B 的寫入 1.5 萬次漏了大約 2000 到 2800 次；cap-std 往 mh 目錄漏了 100 到 260 次。
- `O_NOFOLLOW_ANY` 不是只看最後一段：路徑中間有 symlink 也會被拒絕。單獨測過，沒有靠前面的檢查。它在 rustix 裡沒有名字，要用數值 `0x20000000`，不用寫 unsafe。
- **mh 的目錄還不存在時，換一種寫法就能繞過比對。** 檔案系統不分大小寫，也不分 Unicode 的組合方式。`.mh-late` 還不存在時，寫 `.MH-LATE/x.txt` 會被放行，之後 mh 用的就是同一個目錄。`é` 的兩種編碼也一樣。先把四個目錄建好、再解析它們的路徑，就全部擋下來了，因為解析會得到硬碟上真正的名稱。
- `/.vol/<裝置>/<inode>` 和 `/System/Volumes/Data` 開頭的路徑打得開同一個檔案，E 都拒絕。
- 每讀一次檔 22 微秒，cap-std 要 65 微秒。
- 有一次，目錄改名之後舊名稱仍然找得到它，`ls` 卻看不到，過了幾分鐘還是這樣。發生在兩條執行緒不停改名和寫檔的時候，之後重跑兩次沒有再出現。它讓實驗程式卡住，沒有造成漏出。

### Profile 的錯誤位置的結果

2026-12-30 做，用 toml 1.2.3。

做法：一個簡化的 `mh-profile`，加六個插件的設定型別。32 份 profile 裡有 30 份各寫錯一個地方，錯的那一行做了記號，看回報的檔案和行號是不是那一行。16 項檢查全過。

- 把區塊當成 `toml::Table` 交給插件的話，錯誤沒有位置。
- toml 的 `DeTable` 保留每個 key 和每個值的位置，內容可以改。`mh-profile` 把每個檔案的位置平移到同一條數線上，疊加之後光看位置就知道是哪個檔案。插件拿到的是一個 handle，用它把區塊轉成自己的型別。
- 26 種一般的錯都指到對的檔案和行：
  - 不認識的欄位，包括 dotted key、inline table、巢狀的 table、array of tables 這幾種寫法。
  - 型別錯、enum 的值錯、型別自己 parse 失敗（例如位址）。
  - 少了必填的欄位：指到區塊的表頭；沒有區塊時指到啟用這個插件的那一行。
  - 清單裡不認識的插件、替沒啟用的插件寫的區塊、不認識的頂層 table、語法錯、重複的 key。
  - `extends` 之後，使用者檔案裡的錯指到使用者的檔案，內建 profile 裡的錯指到內建的檔案。
- 帶 tag 的 enum（`#[serde(tag = "...")]`）和 `#[serde(flatten)]` 會讓位置消失，因為 serde 先把內容存進暫存區。這時型別錯只指得到區塊的表頭。

不認識的欄位有兩種把關方式，各有漏洞：

| 情況 | 每個 struct 寫 `deny_unknown_fields` | `mh-profile` 用 serde_ignored 包住 |
| --- | --- | --- |
| 一個區塊裡有兩個不認識的欄位 | 只報第一個 | 兩個都報 |
| 某個 struct 忘了寫 attribute | 默默接受 | 不受影響 |
| 帶 tag 的 enum | 報得出來，位置退到區塊的表頭 | 默默接受 |
| `flatten` | 默默接受 | 默默接受 |

一個給插件作者用的測試抓得到上表每一種默默接受：拿一份合法的設定，在每一層 table 各加一個型別沒有的 key，確認每一份都被拒絕。

疊加的行為也確認了：table 逐欄位合併，array 整個換掉，被 `remove` 的插件不會被建立，路徑開頭的 `~/` 在讀值的時候展開。

寫進了 [profiles.md](profiles.md)。

### HTTP 和 SSE 的結果

2026-12-30 做，用 reqwest 0.13.6，debug build。對象是同一個 process 裡的 HTTP/1.1 和 HTTP/2 測試 server。23 項檢查全過。

| 問題 | 結果 |
| --- | --- |
| 在 dev shell 裡編得起來嗎 | 能，不用加東西。reqwest 預設的 TLS 是 rustls 加 aws-lc-rs，只要 C compiler，不用 cmake 和 OpenSSL。連同相依共 133 個 crate，第一次編 23 秒 |
| TLS 通嗎 | 通。憑證用系統的，NixOS 上不用另外設定。OpenAI、Anthropic、OpenCode 都走 HTTP/2 |
| SSE 怎麼 parse | 自己寫的 parser（80 行）和 eventsource-stream 0.2.3 都對。一段包含各種寫法的串流，在每個 byte 切開共 384 種切法，兩者的結果都跟規則一致，包括被切開的多 byte 字元、`\r\n`、註解和多行的 `data` |
| 丟掉回應就能取消嗎 | 能，server 在 1 毫秒內知道。HTTP/1.1 是關掉連線，下一個請求開新的；HTTP/2 只重設那一條 stream，連線繼續用。還在等回應開頭時丟掉請求，HTTP/1.1 也在 1 毫秒內關掉連線；HTTP/2 的測試 server 看不到這件事，沒有量到 |
| 逾時怎麼設 | `read_timeout` 量的是兩次讀取之間的時間：server 沉默 300 毫秒後得到逾時，一直有資料的 1.5 秒串流不受影響。`timeout` 量的是整個請求，同一條串流在 500 毫秒被切斷，所以串流不能用它 |
| Body 提早結束 | Server 正常結束 body 但少了最後的事件時，client 看不到任何錯誤。只有「沒收到結束事件」能說明回覆不完整 |
| 連線中途斷掉 | 得到錯誤。reqwest 把它歸在 `is_decode()`，不是 `is_body()`；逾時另外是 `is_timeout()`；連不上是 `is_connect()` |
| 429 和 5xx | `send()` 回傳 `Ok`，要自己看 status。`retry-after` 讀得到。502 的 body 可以是 HTML |

另外用不帶 key 的請求看了各家怎麼拒絕：

- 錯誤 body 的形狀有三種。OpenAI 是 `{"error": {"message", "type", "param", "code"}}`。Anthropic 是 `{"type": "error", "error": {"type", "message"}, "request_id"}`。OpenCode 的 gateway 自己產生的錯誤少了 `code` 和 `param`，而且在 Responses 的端點上兩種形狀都出現過。所以解析錯誤要寬鬆：找得到 `error.message` 就用，找不到就用整段文字。
- Request id 的 header 各家不同：`x-request-id`、`request-id`、`x-opencode-log-id`。
- Zen 的免費模型不帶 key 時回 429，`retry-after` 是 4383 秒，訊息說免費模型只給 OpenCode 自己的 client 用。`retry-after` 很長時不該照著等。

真實的 Responses 串流另外做，見[下一節](#responses-的真實串流的結果)。

寫進了 [LLM provider](llm-auth.md#llm-provider)。

### Responses 的真實串流的結果

2026-12-30 在 macOS 上做，程式是 `probes/responses-stream`。全部經過 OpenCode Go，主要用 `gpt-6-luna`，每個情境只跑一到兩次。Gateway 有可能改過請求或事件；用方案額度直接連 OpenAI 的差別在 [SIWC 的結果](#siwc-的結果)。用 OpenAI 的 API key 沒有測。

| 問題 | 結果 |
| --- | --- |
| 事件的順序 | `response.created`、`response.in_progress`，每個 item 一組 `output_item.added` 到 `output_item.done`，最後是 `response.completed`。用量只在最後一個事件裡 |
| Item 會交錯嗎 | GPT 和 Grok 不會。經過 gateway 轉換的模型會：GLM、Claude 和 Gemini 的兩個 tool call 同時開著，GLM 的推理區塊在文字開始之後才結束 |
| 平行的 tool call | 一次回覆裡有兩個 `function_call`，各有自己的 `call_id` |
| Tool 的三種宣告方式 | 直接放在 `tools`、放進 namespace、用 `additional_tools` 都通。放進 namespace 時，`function_call` 多一個 `namespace` 欄位，`name` 不含前綴 |
| 推理區塊 | `store: false` 時預設就帶 `encrypted_content`，不用 `include`。一次回覆可能有很多個，最多看到 11 個。原樣送回去可以用，input 從 232 變成 257 個 token |
| 送回別的模型或壞掉的推理區塊 | 在 Go 上不會報錯。`gpt-5.6-luna` 收到 `gpt-6-luna` 的，或密文被改過時，input 都是 232 個 token，跟沒送一樣 |
| 去掉 item 的 `id` | 可以，推理區塊照樣有效 |
| 有 tool call 但沒有結果 | 拒絕：`No tool output found for function call`。HTTP 是 200，第一個事件就是 `error` |
| 串流中途的錯誤 | Context 超過上限時 HTTP 是 200，先收到 `response.created` 和 `response.in_progress`，再收到 `error`，`code` 是 `context_length_exceeded` |
| 輸出被 `max_output_tokens` 切斷 | 以 `response.incomplete` 結束，有用量，`incomplete_details.reason` 是 `max_output_tokens`。可能只有推理，沒有文字 |
| Prompt cache | 6316 個 token 的 input，第二次有 6304 個從 cache 讀。`usage` 另外有 `cache_write_tokens` |
| 最長的沉默 | 兩個事件之間最多 9.4 秒，出現在 Claude。`gpt-6-luna` 用 `high` 想了 50 秒，中間最多停 5 秒，不要求摘要時也一樣。第一個事件最慢 7.7 秒，出現在 Gemini |

- `error` 事件的內容在 `error` 物件裡：`{"type": "error", "error": {"message", "type", "param", "code"}}`。
- 錯誤的 `type` 不能用來決定要不要重試：Go 沒有的模型回 400，`type` 卻是 `server_error`。
- Item 的種類只能看 `type`，不能看 `id` 的開頭。Muse 有一則 `message` 的 id 是 `rs_` 開頭。
- `message` 有 `phase` 欄位，值是 `commentary` 或 `final_answer`。OpenAI 要求送回歷史時保留它。不是每個模型都有。

只有 gateway 才有的事：

- Go 的請求一定要帶 `x-opencode-session`，少了就回 400 `MissingSessionID`。
- 有 Go 訂閱的 key 用 Zen 的 URL 呼叫 Go 已經包含的模型時，回 403，訊息要求改用 Go。
- 不接受 `previous_response_id`。
- **Gemini 走 Chat Completions 和 Responses 都可以**，包括 tool call 和帶結果的第二輪。走 Responses 時 tool 不能帶 `strict: true`，不然回 400。Gateway 把 Google 的 thought signature 包在推理區塊的 `encrypted_content` 裡，裡面有 session id；換了 session id 還能不能用沒有測。這是在 Go 上測的，Zen 沒有測。

還沒回答的：用 OpenAI 的 API key 時的錯誤事件，以及 429 真正的 `retry-after`。`max` 會沉默多久在[下一節](#chat-completions-和-messages-的真實串流的結果)量過了。

寫進了 [LLM provider](llm-auth.md#llm-provider)。

### Chat Completions 和 Messages 的真實串流的結果

2026-12-30 在 macOS 上做，程式是 `probes/llm-protocols`。全部經過 OpenCode Go，沒有直接連過任何一家廠商。Chat Completions 用 GLM、Kimi、MiniMax、MiMo 各一個便宜的模型，Messages 用 `claude-haiku-5-5`、`qwen3.8-flash` 和 `minimax-m3`。多數情境只跑一到兩次。

做法：第一輪讓模型先想再同時呼叫兩個 tool，第二輪把歷史送回去，每次改掉一個地方，看 input 的 token 數和有沒有報錯。

| 問題 | Chat Completions | Messages |
| --- | --- | --- |
| 結束的樣子 | 最後一個 chunk 有 `finish_reason`，接著是 `[DONE]`。`stream_options.include_usage` 打開時有用量 | `message_delta` 帶 `stop_reason` 和用量，接著是 `message_stop` |
| 平行的 tool call | 7 個模型都在一次回覆裡呼叫兩個，用 `index` 分開 | 同左，每個 call 是一個 content block |
| 內容會交錯嗎 | GLM 會：文字開始之後推理還在繼續。其他三個不會 | 不會 |
| 推理在哪裡 | 看 gateway 後面是誰。同一個 `mimo-v2.6-flash`，有時是 `reasoning_content`，有時是 `reasoning` 加 `reasoning_details` | `thinking` block。Claude 預設的文字是空的，內容在 `signature` 裡；Qwen 有文字，`signature` 是空的 |
| 推理送回去有用嗎 | GLM 540 對 422 個 token，Kimi 814 對 387。MiniMax 那次沒有推理 | Claude 857 對 618，Qwen 1008 對 465，MiniMax 988 對 720 |
| 推理少了或被改過 | 不報錯 | Claude 的 `signature` 壞掉時回 400；Qwen 和 MiniMax 不報錯 |
| 別的模型的推理 | 不報錯 | MiniMax 的送給 Claude 時回 400 `Invalid signature in thinking block`。Claude 的送給 Qwen、Qwen 的送給 MiniMax 都不報錯 |
| 有 tool call 但沒有結果 | 四個模型都接受，有的會再呼叫一次 | Claude 回 400；Qwen 和 MiniMax 接受 |
| Context 超過上限 | HTTP 400，`code` 是 `context_length_exceeded` | HTTP 400，`type` 是 `invalid_request_error`，沒有 `code`，只有訊息寫 `prompt is too long` |
| 被 `max_tokens` 切斷 | `finish_reason` 是 `length`，可能只有推理 | `stop_reason` 是 `max_tokens`，可能只有推理 |
| 不認識的欄位 | GLM 忽略 | Claude 回 400 |
| 用量 | `prompt_tokens` 包含從 cache 讀的 | `input_tokens` 不包含從 cache 讀和寫進 cache 的，要自己加 |

- MiMo 去掉推理之後 token 數幾乎不變，換了 session id 也一樣，但把 tool call 的 id 改掉就少了一半以上。看起來是上游用 call id 記住了推理。所以 call id 要原樣送回去，不能換成 mh 自己的。
- 兩種協定都沒有遇到串流中途的錯誤，所以它的形狀還沒看過。Anthropic 的文件說會有 `error` 事件，例如 `overloaded_error`。

**Claude 的推理跟它前面的內容綁在一起**，包括 `system`、`tools` 和每一則更早的訊息。改掉其中一個，或拿掉中間的一個推理區塊，它就失效，見 [Anthropic 的文件](https://platform.claude.com/docs/en/build-with-claude/preserved-thinking)。

| 用 `claude-haiku-5-5` 改了什麼 | 沒有另外要求時 | 要求 `drop_block` 時 |
| --- | --- | --- |
| 沒有改 | 推理有效 | 推理有效 |
| `system` 多一句 | 仍然有效，API 回報 `thinking_mismatch_allowed` | 推理被丟掉，請求成功 |
| 多一個 tool | 沒有測 | 同上 |
| 改一個 tool 的說明 | 仍然有效 | 沒有測 |
| 改第一則使用者訊息 | 仍然有效 | 同上 |

- 文件說較新的模型（Opus 5.6、Sonnet 5.6 等）預設就會回 400。這裡沒有用它們測。
- 要求 `error` 時應該回 400，但 6 次都是 200，推理被丟掉，原因是 `organization_binding_mismatch`。沒有改任何東西時，12 次裡也有 2 次因為這個原因被丟掉。看起來 Go 後面有不只一個 Anthropic 帳號，換到另一個帳號時推理就讀不到。這是推測，但結果是確定的：經過 Go 時，Claude 的推理有時會不見，而且不報錯。
- Qwen 和 MiniMax 收到 `block_binding` 時不報錯。

用最高的 effort 做一個難題，讀 100 秒就停：

| 模型 | 最久沒有事件 | 最久沒有任何位元組 |
| --- | --- | --- |
| `gpt-6-luna`，Responses，要或不要摘要 | 5 秒 | 5 秒 |
| `gpt-6-luna`，由 gateway 轉成 Chat Completions | 99 秒以上，第一個事件之後就沒有了 | 15 秒 |
| `claude-haiku-5-5`，有摘要 | 1.9 到 7.4 秒 | 1.9 秒 |
| `claude-haiku-5-5`，`display` 是 `omitted` | 36 秒 | 15 秒 |
| `glm-5.3-flash` | 0.5 到 7.2 秒 | 0.6 秒 |

- 沉默時 gateway 大約每 15 秒送一行 SSE 註解 `: keep-alive`。它不是事件，但會重設 reqwest 的 `read_timeout`。
- Claude 自己的 `ping` 大約每 30 秒一次。直接連 Anthropic 時沒有 gateway 的註解，所以兩次讀取之間的時限要明顯比 30 秒長。

寫進了 [LLM provider](llm-auth.md#llm-provider) 和[預設的 agent loop](agent.md#預設的-agent-loop)。

### SIWC 的結果

2026-12-30 在 macOS 上做，程式是 `probes/siwc`，推理的部分用 `probes/responses-stream` 的 `plan`，模型是 `gpt-6-luna`。同一台電腦上用兩個 host id 各登入一次，`server` 那份代表要搬走的憑證，沒有真的搬到另一台機器。

| 問題 | 結果 |
| --- | --- |
| 用 server 的 host id 登入 | 可以。沿用第一次核發的 `client_id`，只換 host id。拿到的憑證能列模型、推理、refresh |
| 同一個 `client_id` 底下的兩份 session | Refresh 互不影響：`server` refresh 之後，`laptop` 的 access token 照樣能用，也能自己 refresh。撤銷也一樣：撤銷 `server` 之後，`laptop` 照常使用和 refresh |
| 撤銷之後 | 撤銷 refresh token 回 200，body 是空的。那份 session 的 access token 馬上失效，回 401 `token_revoked`；refresh 回 400 `invalid_grant` |
| 推理帶到下一輪 | 可以，不用 `include`。同一個問題，帶著推理區塊時 input 是 128 個 token，去掉是 58 個 |
| 壞掉的推理區塊 | 回 400 `invalid_encrypted_content`，整個請求失敗。Go 是默默丟掉 |
| 方案額度的推理區塊送到 Go | 默默丟掉，input 是 58 個 token。反方向沒有測 |
| 提早 refresh | 不會被拒絕。`earliest_refresh_at` 在 54 分鐘後，但剛拿到就 refresh 也成功。舊的 access token 之後還能用 |

跟 Go 不一樣的地方：

- 成功的串流**沒有 `content-type`**。要用 status 判斷，不能檢查是不是 `text/event-stream`。
- 推理摘要一段只來一個 delta，不是逐字。兩個事件之間最多停了 10.3 秒。
- 多一種 `response.metadata` 事件，位置不固定，內容是審查的分類。不認識的事件要跳過。
- 欄位不支援、`role` 是 `system`、`input` 是字串，都回 400 `{"detail": "..."}`，沒有 `error` 物件。模型不存在時兩個都有。
- 文件說不行、但這次沒有被拒絕的：直接放在 `tools` 的 function、`max_output_tokens`。還是照文件做，因為流程還在 preview。
- `GET /v1/models` 的形狀跟一般的不同：清單在 `models`，名稱是 `slug`，上限是 `context_window`，只顯示 `visibility` 是 `list` 的。
- 同一個模型的 context 上限會因 provider 而不同：`gpt-6-luna` 在方案額度是 272,000，在 Go 是 1,050,000。
- Callback 帶有 `iss`。沿用 `client_id` 登入時，callback 沒有 `client_id`。

寫進了 [LLM provider 與登入](llm-auth.md)。

### Gateway 的模型清單

做 HTTP 的實驗時查到，OpenCode 兩個 gateway 的模型清單不用 key 就拿得到：`GET https://opencode.ai/zen/v1/models` 和 `GET https://opencode.ai/inference/go/v1/models`。下面是 2026-12-30 的內容。

- 每個模型有一個 `api` 欄位，列出它支援的協定和各自的 base URL。另外有 `recommended_api`、context 的上限和價格。
- Base URL 是每種協定一個，不是每個 provider 一個。Zen 的 Chat Completions 和 Responses 在 `https://opencode.ai/inference/openai/v1`，Messages 在 `https://opencode.ai/inference/anthropic/v1`。Go 的多一段 `/go`。
- Zen 有 93 個文字模型，每個只列一種協定：

  | 協定 | 模型數 | 廠商 |
  | --- | --- | --- |
  | Responses | 36 | OpenAI 26、Meta 6、xAI 4 |
  | Chat Completions | 28 | DeepSeek、MiniMax、Moonshot、Zhipu、NVIDIA 等 |
  | Messages | 19 | Anthropic 16、Alibaba 3 |
  | Google 的 `generate-content` 和 `interactions` | 10 | Google |

- Zen 上的 10 個 Gemini 都只列 Google 的兩種協定，沒有 Chat Completions。文件說每個文字模型也能透過其他協定呼叫，但清單上看不到這件事。後來在 Go 上[實測](#responses-的真實串流的結果)是通的。
- Go 有 34 個文字模型：Chat Completions 21 個、Messages 7 個、Responses 6 個、Google 的格式 1 個。其中一個同時列了 Chat Completions 和 Messages。

這回答了[未決問題](decisions.md#未決問題)裡「OpenCode Go 每個模型走哪種協定」。寫進了 [LLM provider](llm-auth.md#llm-provider)。

### 推理的強度和摘要的結果

2026-12-30 在 macOS 上做，程式是 `probes/reasoning-effort`。全部經過 OpenCode Go，每個組合只跑一次。題目是一個要想一下的算術題，所以看得出推理多寡的差別。

| 問題 | Responses | Messages | Chat Completions |
| --- | --- | --- | --- |
| 強度的參數 | `reasoning.effort` | `output_config.effort` | `reasoning_effort` |
| 要摘要的參數 | `reasoning.summary` 設成 `auto` | `thinking` 的 `display` 設成 `summarized` | 不用，推理的文字本來就在串流裡 |
| 摘要在哪些事件 | `response.reasoning_summary_text.delta`，前後是 `response.reasoning_summary_part.added` 和 `.done`。`reasoning` 這個 item 結束時，`summary` 裡有整份 | `content_block_start` 開一個 `thinking` block，文字在 `thinking_delta`，最後是一個 `signature_delta` | `delta.reasoning_content` |
| 不帶強度 | 照常推理，用 provider 的預設值 | 同左 | 同左 |
| 清單沒有列的等級 | `gpt-6-luna` 回 400 `unsupported_value`，訊息列出可以用的等級。`grok-4.7` 收下 `max`，不報錯 | `claude-haiku-5-5` 回 400，訊息列出可以用的等級。`qwen3.8-flash` 收下 `high`，不報錯 | `glm-5.3-flash` 收下 `medium`；`kimi-k3.2-flash` 收下 `none`，而且真的不推理了 |
| 清單沒有強度這一項的模型 | 沒有測 | `minimax-m3` 收下 `high`，不報錯 | `mimo-v2.6-flash` 收下 `high`，不報錯 |

- 強度有作用。`gpt-6-luna` 的推理 token：`none` 是 0，`low` 93，`high` 142，`max` 175。`glm-5.3-flash`：`low` 131，`high` 150，`max` 630。`grok-4.7` 不帶強度時用了 5,904 個，比 `max` 的 4,498 還多。
- `claude-haiku-5-5` 在 `low` 時這一題完全沒有推理，串流裡沒有 `thinking` block。所以「這則回覆沒有推理」是正常的情況，不是錯誤。
- `none` 是一個等級，不是「不帶」。`gpt-6-luna` 帶 `none` 時沒有任何 `reasoning` 的事件；`kimi-k3.2-flash` 帶 `none` 時答錯了。
- 清單的 `effort_updates` 是 `false` 的四個模型（`glm-5.3-flash`、`kimi-k3.2-flash`、`qwen3.8-flash`、`grok-4.7`），第二輪換一個強度都成功，沒有報錯。前三個的 input token 數跟不換的時候一樣或只差 12 個；`grok-4.7` 的 input 這次沒有記下來。所以這個欄位擋不住請求。它可能只跟 cache 有關，這次沒有量 cache。
- 沒有列的等級會不會被拒絕因模型而異，所以 mh 自己照清單檢查，不靠 provider 的錯誤。
- 方案額度這次沒有重測，因為環境裡沒有它的 token。[SIWC 的實驗](#siwc-的結果)用過 `reasoning.effort` 是 `medium`，也收到了摘要的事件，一段摘要只來一個 delta。方案額度收不收 `xhigh` 和 `max`，以及它的模型清單有沒有列等級，還不知道。

寫進了[推理的強度和顯示](llm-auth.md#推理的強度和顯示)。

### 系統通知的結果

2026-12-30 做，程式是 `probes/notify`，用 `notify-rust` 4.19.1。macOS 是 26.7.2，binary 沒有打包成 app；有沒有送達是看系統通知服務 `usernoted` 的 log。Linux 是 OrbStack 裡的 Debian 容器，沒有桌面。

| 問題 | 結果 |
| --- | --- |
| 沒有打包的 binary 在 macOS 上發得出通知嗎 | 可以，但只能用舊的 `NSUserNotification`，而且要借另一個 app 的名義。通知上的名稱和圖示是那個 app 的，不是 mh |
| 借哪個 app | 借 Terminal 和 Script Editor 時，`usernoted` 記下 `Delivering` 和 `Presenting`。借 Finder 時被拒絕：`Legacy client com.apple.finder connecting to modern client`。借 Console 時系統先跳出一則要求通知權限的詢問 |
| 被拒絕時函式庫怎麼說 | 照樣回傳成功，11 微秒就回來。`mac-notification-sys` 找不到叫 `mh` 的 app 時預設借 Finder，所以 `notify-rust` 的預設用法在這台 Mac 上發不出通知，而且看不出來 |
| `osascript` 的 `display notification` | 送達，名義是 Script Editor。點了會打開 Script Editor，mh 收不到 |
| 點了通知能把視窗帶到前面嗎 | 沒有測到。做實驗時沒有人在電腦前，而且這台 Mac 開著專注模式，通知直接進了通知中心，沒有跳出來。`mac-notification-sys` 有等點擊的呼叫，它佔住一條執行緒直到通知被點或被關掉 |
| Linux 上沒有 session bus | `show` 在 0.2 毫秒內回傳錯誤，說連不上 bus。沒有卡住，也沒有 panic |
| Linux 上有 bus 但沒有通知服務 | 1.2 毫秒內回傳 `org.freedesktop.DBus.Error.ServiceUnknown` |
| Linux 上有通知服務 | 沒有測 |

- 沒有測 `UNUserNotificationCenter`。它要 app bundle 和使用者的授權，mh 現在兩樣都沒有。要用它，得先把 mh 打包成 app。
- 在 macOS 上「回傳成功」不代表送達，所以 `ui-shell` 不能靠回傳值決定要不要退回視窗裡的通知。
- 借來的名義是 Terminal 時，點了通知之後前景是 Terminal 還是 mh，要有人點一次才知道：`PROBE_BUNDLE=com.apple.Terminal cargo run --manifest-path probes/notify/Cargo.toml -- click 30`。

2026-12-31 把 mh 打包成 [mh.app](profiles.md#macos-的-app)，改用 gpui 0.3.0 自己的系統通知，它走的就是 `UNUserNotificationCenter`。用 `open` 打開真的 app、讓 Finder 在前景，再從另一個 client 送一則訊息，看 `usernoted` 的 log：

- 通知以 `dev.mh.desktop` 的名義送出，系統收下了，沒有錯誤。Ad-hoc 簽章就夠。
- 系統同時送出一則詢問權限的通知。還沒回答時，mh 的那一則只進通知中心，不會跳出來。
- 允許之後，用設定頁的「Send a test」發一則：`usernoted` 記下 `Presenting`，有人點了它，系統把 mh 帶到前面。這是 2026-12-31 在真的 app 裡做的。
- 在那之前，沒有得到允許的時候，系統對詢問的回答是 `didGrant: 0`，畫面上什麼都沒有，mh 也沒有說。gpui 不把這個回答交給 mh。
- Session 自己發的通知，有人在真的 app 裡點過，會顯示那個 session。

寫進了[系統通知](ui.md#系統通知)。

### 影子 git 目錄的快照的結果

2026-12-31 做，程式是 `probes/git-snapshot`，git 2.54.0，macOS 的 APFS。快照是 `git --git-dir=<影子> --work-tree=<目錄> add --all` 再 `write-tree`。實驗自己造一個 repo：每個檔案約 1 KB，另外有被各種規則排除的檔案、一筆 staged 的修改和一個 stash。

| 問題 | 結果 |
| --- | --- |
| 第一次要多久 | 50,000 個檔案 16.4 秒，影子目錄 208 MB：每個檔案變成一個鬆散的物件，時間花在建檔案 |
| 讓第一次變快 | 影子目錄設 `core.bigFileThreshold = 1`，新的內容全部寫進一個 pack：4.1 秒，19 MB。讓影子借用使用者 repo 的物件（`alternates`）是 3.2 秒，但使用者的 `git gc` 之後快照可能缺物件，所以不用 |
| 之後每次要多久 | 沒有變動時 0.11 秒；改了 13 個檔案 0.12 秒。兩個 tree 的 diff 約 10 毫秒，讀出一個舊檔案約 6 毫秒 |
| 真的 repo | mh 自己，298 個檔案：第一次 0.11 秒，之後 15 毫秒 |
| 不是 repo 的大目錄 | cargo 的原始碼目錄，約 119,000 個檔案、2.9 GB：第一次 40 秒，之後每次 0.55 秒，影子目錄 420 MB |
| `.gitignore` | 照做，目錄和樣式都是 |
| 全域的排除規則 | 照做：`core.excludesFile` 來自使用者的設定，影子目錄也讀得到 |
| 使用者 repo 自己的 `.git/info/exclude` | 不會照做，因為它跟著 git 目錄走。每次快照之前把它抄到影子目錄的 `info/exclude` 就照做了 |
| 使用者的 `.git` 有沒有被動到 | 沒有。快照前後 index 的內容和修改時間、每個 ref、stash、物件的數量和 `.git` 裡的檔案清單都一樣；staged 的修改還在 |
| 只在 index 或 stash 裡的東西 | 快照記的是工作目錄：staged 的新檔案在裡面，只在 stash 裡的不在 |
| 不是 repo 的目錄 | 能用，目錄裡的 `.gitignore` 也照做，沒有多出 `.git` |
| 目錄裡面另一個 repo | 只記成一個指到它的 commit 的項目，裡面的檔案不在快照裡。那個 repo 裡沒提交的修改就看不到 |
| 大檔案 | 11 MB 的檔案照樣進了快照。git 沒有照大小略過的設定，要自己擋 |

- 設了 `core.bigFileThreshold = 1` 之後，git 把每個檔案都當成 binary，diff 沒有內容。所以它只寫在影子目錄的設定裡給 `add` 用，讀 diff 的命令要用 `-c core.bigFileThreshold=512m` 蓋過去。
- 使用者的 repo 在 commit 之後會在背景跑 `git gc --auto`，它跟快照沒有關係，但實驗一開始因此誤以為 `.git` 被動到了。測試要先把那個 repo 的 `gc.auto` 關掉。
- 沒有在 Linux 上量。沒有試過 submodule、LFS、sparse checkout，也沒有試過檔案在快照途中被改。

寫進了[快照](workspace.md#快照)。

### 終端機的元件的結果

2026-12-31 做，程式是 `probes/gpui-terminal`，用 `alacritty_terminal` 0.26.0 和 `portable-pty` 0.9.0。程式在真的 PTY 裡開 `/bin/sh`，gpui 不開視窗，畫進 texture 再存成圖片。格子是 110 欄 34 行，在 macOS 上用 release build。

| 問題 | 結果 |
| --- | --- |
| 全螢幕的程式畫得對嗎 | 對。vim（語法上色、行號、左右分割）、`less` 和 `top` 的圖片都看過，文字、顏色和游標的位置正確 |
| 顏色和樣式 | 16 色、256 色、true color、粗體、斜體、底線、反白、變暗都對 |
| 寬的字元 | 中日韓的字和 emoji 各佔兩格，後面的字沒有跑掉。做法是寬的字元自己一段，畫在格子的位置上；跟窄的字合在一段裡畫的話，後備字型的寬度會把後面推歪 |
| 組合字元 | `e` 加重音符號畫成一格 |
| 畫格線的字元 | 橫的接得上，直的有縫，因為行高 18 比字高 14 大。要接起來得自己畫這些字元 |
| 改大小 | PTY 和 `Term` 一起改，vim 重畫之後正確 |
| 程式結束後原本的畫面回來嗎 | 回來。vim 結束後，之前 `ls` 的輸出還在 |
| 解析的速度 | 39 MB 帶顏色的輸出 0.16 秒，每秒 238 MB |
| 大量輸出時的 frame time | 每格送進 64 KB：中位數 4.6 毫秒，第 95 百分位 6.3 毫秒。最壞的情況是每一格顏色都不同，3,740 段文字：第 95 百分位 8.5 毫秒。門檻是 16 毫秒，包含 GPU 畫完並讀回圖片的時間 |
| 滑鼠 | 程式要求回報點擊之後，`Term` 的模式看得出來；把點擊照 SGR 的格式寫進 PTY，程式收到了。從滑鼠的位置算出是哪一格，這次沒有做 |
| 輸入法 | 沒有測。這需要一個人在真的視窗裡打字 |

[`TerminalService`](workspace.md#terminalservice) 的快照也試了：把 `Term` 的格子寫成一串位元組，餵給另一個新的 `Term`，再比對每一格的字元、顏色和旗標，以及游標和模式。

| 情況 | 結果 |
| --- | --- |
| 一般的畫面 | 一樣。1 KB，43 微秒 |
| vim、`less`、`top` 開著的時候 | 一樣。3 到 9 KB，0.1 到 0.2 毫秒 |
| 快照之後繼續收輸出 | 晚連上的那個 `Term` 收到快照、再收到跟第一個一樣的位元組：多按幾個鍵、改大小、程式結束之後，兩邊的畫面、回捲和模式都一樣 |
| 捲走的 3,000 行 | 一樣。18 KB，0.6 毫秒 |
| 回捲滿 10,000 行 | 1.0 MB，15 毫秒，放得進一則訊息 |
| 拿快照會不會改到原本的 `Term` | 不會，前後比對過 |

- 程式在另一個畫面（alternate screen）時，原本的畫面也要進快照，不然程式結束後晚連上的那一邊是空的。`Term` 不給另一個畫面的內容，所以先複製現在的格子、換到原本的畫面寫出來、換回去、再把格子放回去；換回去的那一下會把它清掉。
- 快照要跟格子的大小一起送。新的 `Term` 大小不同的話，行會在別的地方折。
- 程式會問終端機問題，例如游標在哪裡，`Term` 用事件把答案交出來。只有 agent 那一端的 `Term` 可以回答；視窗這一端的也回答的話，程式每個答案收到兩次。
- 快照帶不走的狀態：捲動的範圍、tab 的位置、字元集和 kitty 的鍵盤模式，`Term` 沒有給讀它們的方法。全螢幕的程式通常每次重畫都自己設，這次試的三個都沒有出問題。
- `portable-pty` 在 macOS 上能用：開 shell、讀寫、改大小都正常。
- 沒有在 Linux 上做。沒有試過選取、捲動回捲、超連結和 OSC 52 的剪貼簿。

寫進了 [TerminalService](workspace.md#terminalservice)。

### 圖片輸入的結果

2026-12-31 用 `probes/image-input` 做的，走 OpenCode Go 的訂閱。圖片是左半紅、右半藍的色塊，問模型兩邊各是什麼顏色；沒看到圖片就回答 none。`cd probes/image-input && cargo run -- [大圖]`。

- 三種協定各用自己的形狀，都是 base64，都收得到：

  | 協定 | 使用者訊息的 `content` 裡的一塊 |
  | --- | --- |
  | Chat Completions | `{"type": "image_url", "image_url": {"url": "data:image/png;base64,…"}}` |
  | Messages | `{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "…"}}` |
  | Responses | `{"type": "input_image", "image_url": "data:image/png;base64,…"}`，文字那一塊是 `input_text` |

- 試過的九個模型都答對：Chat 的 `kimi-k3.2-flash`、`deepseek-v4.1-flash`、`glm-5.3-flash`、`minimax-m4`，Messages 的 `claude-haiku-5-5`、`qwen3.8-flash`、`minimax-m4`，Responses 的 `grok-4.7`、`muse-ember-1.1`。PNG、JPEG 和 GIF 都試過。
- 經過 gateway 轉換的也收得到：`gemini-4-argon` 走 Chat 和 Responses、`kimi-k3.2-flash` 走 Messages、`claude-haiku-5-5` 走 Chat，清單都沒有列這些走法，圖片照樣到。
- 圖片留在歷史裡，下一個問題照樣答得出來。128 像素見方的 PNG 在 `kimi` 上是 24 個 token，在 `claude-haiku-5-5` 上是 28 個。
- 模型清單的 `modalities.input` 不是「收不收圖片」，是一串 media type，每個模型不一樣：`grok-4.7` 沒有 `image/gif`，`glm-5.4` 只有 JPEG 和 PNG，`glm-5.3` 和 `deepseek-v4-pro` 只有 `text`。所以 `ModelInfo` 要記的是這一串，見[圖片](agent.md#圖片)。
- 送了模型不收的東西，三種結果都有，所以要在送出之前自己擋：
  - `glm-5.3` 回 400：`Invalid image or video input`。
  - `deepseek-v4-pro` 回 200，回覆是空的，沒有任何錯誤。
  - `grok-4.7` 收到 GIF 回 400。`glm-5.3-flash` 的清單沒有 GIF，卻答對了。清單是下限，不是全部。
- Media type 寫錯（內容是 PNG、標成 JPEG）：Messages 回 400，說標的跟內容不一樣；Chat 和 Responses 不在意。所以 media type 要從內容的開頭幾個位元組判斷，不能相信副檔名。
- 2.8 MB 的 PNG（base64 之後 3.7 MB）三種協定都收，在 [`prompt` 的 4 MB 上限](agent.md#agentservice)之內。更大的沒有試。
- 太小的圖片有的模型會看錯：`gpt-5.6-luna` 和 `gpt-6-luna` 把 128 像素的 PNG 看成兩邊都是紅的，512 像素的就對；同一張小圖轉成 JPEG 也對。這是模型的事，跟怎麼送沒有關係，mh 不處理。
- 沒有測的：方案額度（這台機器的環境變數裡沒有它的 token）、直接連 OpenAI 和 Anthropic、WebP、tool 的結果裡帶圖片。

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

- [x] 從命令列送一個 prompt，agent 用 API key 連續用多個唯讀的檔案 tool 完成任務。
- [x] 寫檔的 tool 因為沒有核准插件而被拒絕，模型收到錯誤的 `ToolResult`，turn 繼續。
- [x] [呼叫語意](agent.md#呼叫語意)表的每一列都有測試。`respond` 那一列用一個直接呼叫 `Approvals::request` 的測試插件。
- [x] 取消進行中的 turn 之後，log 符合[不變式](agent.md#log-的不變式)，同一個 session 能繼續對話。
- [x] 第二個 process 用同一個資料目錄啟動時，因為拿不到鎖而失敗，第一個不受影響。
- [x] `tool-fs` 拒絕 `cwd` 以外的路徑、經過 symlink 離開 `cwd` 的路徑，以及 mh 自己的目錄。
- [x] 超過上限的 tool 輸出被截斷，模型能用 `read_output` 讀回其餘的部分。
- [x] 使用者的 profile 能用 `extends` 疊在內建的上面；清單裡有兩個插件提供同一個 Service 時啟動失敗。

### 2b. 補齊

其餘兩種協定、登入、shell 和核准、crash 補救。開工先做 [SIWC 的實驗](#開工前的實驗)。

範圍：`llm-openai-chat`、`llm-anthropic-messages`、`crates/siwc`、`auth-siwc`、`cli-auth`、`tool-shell`、`approval-default`。

完成條件：

- [x] 三種協定各跑通一次有 tool call 的 turn；用 API key 和用 ChatGPT 登入各跑通一次。
- [x] Shell tool 和寫檔的 tool 在命令列出現核准提示，核准後執行；stdin 不是 TTY 時被拒絕。
- [x] 核准之後又被別的 handler 改寫的呼叫不會執行。
- [x] 核准插件在等使用者回答時被卸載，turn 以失敗結束，模型沒有收到「被拒絕」的結果。
- [x] 在 turn 中途殺掉 process，重啟後同一個 session 能繼續對話，包括當時正在等核准的情況。
- [x] 切換 provider 或模型之後，舊的推理區塊沒有被送出。
- [x] 模型呼叫重試時，client 不會看到重複的文字。
- [x] 方案額度用完時，turn 以失敗結束，不重試。

2026-12-30 的結果：

- 透過 OpenCode Go 用 API key 跑過五個模型：`gpt-6-luna`（Responses）、`glm-5.3-flash`（Chat Completions）、`claude-haiku-5-5`、`qwen3.8-flash` 和 `minimax-m3`（Messages）。每個都用 `list_dir` 和 `read_file` 完成任務，接著在同一個 session 用新的 process 再跑一輪。
- 用真的 ChatGPT 帳號在 macOS 上跑過 `mh auth login openai`，再用方案額度的 `gpt-6-luna` 完成一個有兩次 tool call 的 turn。
- `auth-siwc` 的 refresh、撤銷和匯入只對假的 server 測過。
- 「推理屬於另一段對話」的 400、串流中途的錯誤和額度用完，都是照文件的形狀用假的 server 測的，沒有遇過真的。

## 3. Remote

`rpc-server` 和 `rpc-client`。文字 client 不用另外寫，就是 `mh run --profile remote`。

規格：[remote.md](remote.md)、[llm-auth.md](llm-auth.md)

完成條件：

- [x] Mac 上的 client 驅動 Linux 上的 agent。
- [x] turn 進行中切斷網路再恢復，client 收到的 durable 事件沒有缺少也沒有重複，進行中那則回覆的文字靠快照補齊。
- [x] 重送同一個 `prompt` 不會開出第二個 turn，server 重啟後也一樣。
- [x] 重送同一個 `create_session` 不會多出一個 session。
- [x] 斷線和重連時，`rpc-client` 發出[連線狀態](remote.md#連線狀態)的事件。
- [x] Server 沒有匯出的 Service，client 呼叫時得到 `not_exported`。
- [x] 在本機登入後把憑證匯入 server，server 能用它送出請求。
- [x] 重送同一份憑證記錄，不會蓋掉 server 已經 refresh 過的 token。
- [x] Host id 不是 server 的憑證記錄，匯入時被拒絕。

2026-12-30 的結果：

- 在 Linux 容器裡跑 `mh --profile server`，在 macOS 上用 `mh run --profile remote` 連過去，透過 OpenCode Go 的 `glm-5.3-flash` 完成一個有兩次 tool call 的 turn。
- 同一個組合下，在一則 1200 行的回覆中途凍結兩邊之間的轉送程式。兩邊都在大約 30 秒的沉默之後發現斷線；恢復之後畫面上的 1200 行沒有缺少也沒有重複。
- 其餘的條件由 `crates/mh-cli/tests/remote.rs` 檢查：client 和 server 在同一個 process，中間是一個能切斷、能弄丟回應的代理。
- 在兩台真的機器之間跑過：server 在一台 WSL2 的 Ubuntu 上，client 在 macOS 上，中間是 SSH tunnel。用 `mh auth push` 把真的 ChatGPT 帳號的憑證交給 server，關掉匯入、重啟 server 之後，`gpt-6-luna` 完成了有 tool call 的 turn。Client 那一端沒有留下憑證。
- 同一個組合下，在一則回覆中途切斷 tunnel 大約 8 秒，模型是假的。Client 自己重連，文字沒有缺少也沒有重複。
- 搬過去的憑證還沒有在 server 上真的 refresh 過，只用假的 server 測過。
- 從非 loopback 的位址匯入會被拒絕，用上面的容器確認過。

## 4. GUI

`ui-shell`、slot、`ui-chat`、`ui-sessions`、`ui-status`、`ui-auth`，以及 `contrib-core`、`host-admin` 和 `UiFeed` 的遠端 stub。

規格：[ui.md](ui.md)、[remote.md](remote.md)、[llm-auth.md](llm-auth.md)、[profiles.md](profiles.md)

[GUI 框架：gpui](ui.md#gui-框架gpui) 列的幾件事都確認過了，數字在下面的結果裡。

完成條件：

- [x] `desktop` 和 `remote` 兩個 profile 用同一組 UI 插件，程式碼不用改。
- [x] 在 `desktop` 用 `host-admin` 的 Command 停用 `ui-status`，狀態列的項目消失，沒有殘留的 task；再啟用後項目回來。
- [x] 測試直接用 `Runtime` 停用再啟用 `ui-shell`，視窗重新打開，process 沒有結束。
- [x] 沒有顯示伺服器、或環境指到一個連不上的顯示伺服器時啟動 `desktop`，`ui-shell` 進入 Failed 並指出原因；process 沒有 panic，也沒有開出看不到的視窗。
- [x] 斷線重連後，輸入到一半的文字還在；斷線期間狀態列顯示重連中。
- [x] 另一個 client 開了新的 session 後，session 清單不用重新整理就會出現。
- [x] 同一個登入 Command 在 `desktop` 和 `remote` 都能完成登入；`remote` 登入後，本機沒有留下 token。
- [x] Server 上的測試插件註冊的 Command 和 StatusItem 出現在 `remote`，Command 在 server 執行；斷線重連後內容仍然正確。

2026-12-30 的結果：

- 每一項都由測試檢查。`crates/mh-cli/tests/gui.rs` 載入整個 profile 的插件，在沒有顯示伺服器的 gpui app 裡用按鍵和滑鼠操作；`remote` 的測試中間隔著一個能切斷的代理。顯示伺服器連不上的四種環境在 Linux 上用真的 `mh` 測，在 `crates/mh-cli/tests/command.rs`。
- 登入的測試用的 provider 是假的。2026-12-31 有人在 `desktop` 的視窗裡用真的 ChatGPT 帳號登入成功。`remote` 的視窗沒有用真的帳號按過；它跟 `mh auth push` 用同一段登入和匯入的程式，後者在[步驟 3](#3-remote) 用真的帳號在兩台機器之間跑過，本機沒有留下憑證。
- 對話有 5,000 則訊息時，`ui-chat` 的 frame time 第 95 百分位：串流 9.7 毫秒，捲動 8.7 毫秒，門檻是 16 毫秒。在 macOS 上用 release build 量，包含 GPU 畫完並讀回圖片的時間。打開這個 session 用了 0.44 秒。沒有在 Linux 上量。
- 六個 slot 都能在執行期加入和移除 view，由 `plugins/ui-shell/tests/views.rs` 檢查。
- 在 macOS 上跑過真的 `mh`：視窗打開，收到 SIGTERM 後 0.1 秒內以 0 結束。
- 在 Linux 容器裡跑過真的 `mh`：在 X11（Xvfb）和 Wayland（headless 的 sway）上視窗都打開，畫面正確，收到 SIGTERM 後以 0 結束。GPU 是 Mesa 的軟體版本，還沒有在有真的 GPU 的 Linux 桌面上跑過。
- 機器上沒有字型時，GPUI Kit 一初始化就 panic。所以改成連上顯示伺服器、確認有字型之後才初始化，見[執行緒](ui.md#執行緒)。
- 整個 `ci/check.sh` 在 Linux 容器的 dev shell 裡通過。

## 5. JS 插件

`js-host` 和給 JS 的 primitive。

規格：[plugins.md](plugins.md)、[contracts.md](contracts.md)

[Programmatic tool calling](plugins.md#programmatic-tool-calling)（`ptc-quickjs`）跟這一步一起做，另有自己的完成條件。

完成條件：

- [x] 一個 TS 插件註冊 tool、監聽 `tool.before`、加一個 Command，在 `desktop` 和「`server` 加 `remote`」兩種組合都能用。
- [x] 改檔案後插件自動重新載入，不用重啟 mh；新版有語法錯誤時舊版繼續跑。
- [x] 寫成無窮迴圈和超過記憶體上限的插件會被中止；`apply`、handler 或 tool 的 `run` 回傳永遠不完成的 Promise 時，那一次呼叫逾時。三種情況下 mh 都繼續運作。
- [x] 迴圈的每一輪都花在內建函式裡的插件（例如不停 `JSON.stringify` 一個大物件），它的呼叫在 CPU 時限加寬限時間內得到錯誤；它的執行緒還沒結束時，改過的檔案照樣能重新載入。
- [x] JS 插件卸載時，它正在執行的 tool `run` 被取消，agent loop 得到錯誤。
- [x] JS 寫的 tool 能用呼叫 context 去呼叫 `tool-shell`，而且會出現核准請求。
- [x] Manifest 的 `api` 是 `js-host` 不支援的版本時，載入失敗並指出兩邊的版本。

2026-12-30 的結果：

- 每一項都由測試檢查，用的是真的 registry 和真的 `tool-shell`，模型是假的。JS 插件在 `crates/mh-cli/tests/js.rs`，`run_script` 在 `tests/script.rs`，上限本身在 `crates/js-engine/tests/limits.rs`。第一項在 `tests/gui.rs`，同一個 `js/examples/word-count` 在 `desktop` 和「`server` 加 `remote`」各跑一次。
- [`ptc-quickjs` 的完成條件](plugins.md#programmatic-tool-calling)也都有測試。測試把上限調短，例如整段腳本 0.6 秒，沒有真的等 120 秒。
- 在 macOS 上跑過真的 `mh`，換掉執行中的插件：API 版本不合、語法錯誤、無窮迴圈和重新載入，log 都寫對了原因。
- `js/types` 用 TypeScript 5.9 檢查過，範例能通過，幾種寫錯的用法會被指出來。CI 沒有這一項，因為 dev shell 裡沒有 TypeScript。
- 整個 `ci/check.sh` 在 Linux 容器的 dev shell 裡通過。
- 用真的 `gpt-6-luna` 在遠端的 server 上試過 `run_script` 三次。一次沒有提到它，模型自己選了它，用一段腳本讀完 `plugins/` 每個目錄的 `Cargo.toml`，算出來的數字是對的。一次要求它呼叫 `shell`，被拒絕時腳本接住例外，照樣回傳其餘的結果。只試了這三次，不能說明模型多常會用它。

## 6. 視窗和對話

把視窗的版面、session 清單、對話和輸入框補到主流的樣子，再加上核准的模式、設定頁和系統通知。大多是 UI 插件的工作。Agent 這一端要補的是清單和對話用得到的欄位、佇列，以及核准的範圍。

規格：[ui.md](ui.md)、[agent.md](agent.md)、[llm-auth.md](llm-auth.md)

開工先做[系統通知、推理的強度和摘要](#開工前的實驗)兩個實驗。

範圍：`contracts/agent`、`contracts/llm`、`contracts/tools`、`contracts/ui`、`agent-default`、`approval-default`、`tools-core`、`llm-core` 和三個協定插件、`session-sqlite`、`rpc-protocol`、`cli-run`、`ui-native-api` 和五個 UI 插件。[遠端協定的版本](remote.md#連線)改成 `2`。

完成條件：

- [x] 左側欄可以收合和拖寬，重開視窗後寬度和收合的狀態還在。右側欄和底部面板沒有 view 時不佔位置。
- [x] Session 清單照目錄分組，分得出執行中、等你回答、失敗和未讀。另一個 client 讓 session 開始等核准時，這一邊的清單不用重新整理就會變。
- [x] 改名、封存和刪除在 `desktop` 和 `remote` 都能用，另一個 client 的清單跟著變。訂閱刪掉的 session 回傳 `NotFound`；重送同一個刪除請求回傳成功。
- [x] Turn 進行中送出的訊息排進佇列，turn 完成後依序開始。改成插話的訊息在下一次模型呼叫之前進到對話裡。排著的訊息可以拿掉。
- [x] Turn 被取消或失敗時，排著的訊息全部退回，文字回到輸入框，沒有自動開始下一個 turn。
- [x] 排隊的請求用同一個 key 重送，不會多排一則；它已經變成 turn 時，重送回傳那個 turn。
- [x] 核准卡片的四種答案各有測試：這一次、這個 session、這個目錄、拒絕並附說明。記住之後，同一個 session 裡相符的呼叫不再詢問；範圍是目錄時，同一個目錄的新 session 也不再詢問。拒絕的說明出現在模型收到的 `ToolResult` 裡。
- [x] 命令裡有 `;`、`|` 或 `$(` 時，開頭相符的規則不生效，照常詢問。
- [x] `Ask` 每次都問；`AcceptEdits` 下 `write_file` 和 `edit_file` 不問，`shell` 照問；`Full` 都不問。Turn 進行中改模式，下一個呼叫就生效。
- [x] 沒有載入核准插件時，不管模式是什麼，有副作用的呼叫仍然全部被拒絕。
- [x] 對話顯示推理的摘要和花的時間；連續的唯讀呼叫收成一行；`edit_file` 顯示 diff；`shell` 顯示執行中的輸出和結束的狀態；turn 的結尾顯示時間、token 和金額。
- [x] 改了推理強度之後，三種協定送出的請求各帶著對應的參數；清單說不支援的模型不帶。
- [x] 模型清單有價格的模型，`Usage` 的 `cost` 有值；沒有價格的仍然是 `None`。
- [x] 視窗不在前景時，turn 結束和核准請求各發一則系統通知；點了之後視窗回到前面，顯示那個 session。
- [x] 設定頁能新增和移除 API key，新的 key 下一個請求就生效。不是從 loopback 來的 `set_api_key` 被拒絕。
- [x] 設定頁改的快捷鍵和外觀馬上生效，重開之後還在。
- [x] 對話有 5,000 則訊息時，[frame time 的門檻](ui.md#gui-框架gpui)仍然成立。

2026-12-31 的結果：

- 每一項都由測試檢查，用的是真的插件和假的模型。系統通知另外由人在真的 app 裡試過。
  - Agent 這一端在 `crates/mh-cli/tests/queue.rs` 和 `tests/sessions.rs`，經過 RPC 的在 `tests/remote.rs` 的 `what_a_session_can_do_from_far`。價格在 `plugins/llm-core`，三種協定的強度和摘要各在自己的 `tests/calls.rs`。
  - 視窗在 `tests/gui.rs`，一樣是沒有顯示伺服器的 gpui app：版面、設定、session 清單、兩個 client 共用一台 server 時的清單、對話的各種列、turn 進行中送出的訊息、核准的四種答案、模型和模式、API key 和模型選單。
  - 「不是從 loopback 來的 `set_api_key` 被拒絕」在 `plugins/rpc-server/src/dispatch.rs` 的測試裡：三個本機位址收下，三個外面的位址被拒絕，回應裡沒有那把 key。
- 系統通知那一項，測試換掉了發通知的那一層，確認的是：視窗不在前景時，核准請求、turn 完成和 turn 失敗各交出一則，標題是 session 的標題，內文不帶對話的內容；點了之後視窗顯示那個 session。2026-12-31 之後 macOS 上的通知由打包好的 mh.app 自己發，有人在真的 app 裡試過，看得到，點了會回到那個 session，見[系統通知的結果](#系統通知的結果)。
- 對話有 5,005 列時，frame time 第 95 百分位：回覆逐字進來時 7.07 毫秒，一次捲一列時 6.64 毫秒，門檻是 16 毫秒。這次用的是 `ui-chat` 真的列，每個 turn 有推理、兩個唯讀呼叫、一個改檔、一個命令、一段 markdown 和結尾。在 macOS 上用 release build 量，包含 GPU 畫完並讀回圖片的時間：`cargo run -p ui-chat --release --features measure --example frames`。沒有在 Linux 上量，也沒有量從資料庫打開這個 session 要多久。
- 測試找到三個會傷到使用者的問題，都修了：
  - 在核准卡片的說明欄位裡按 Enter，原本同時被卡片當成「允許一次」。現在卡片只在自己有焦點時才收 Enter 和 Esc。
  - 剛建立的 session 可能比清單早出現在畫面上，清單原本把它當成被刪掉的，把畫面切回新的 session。現在只有收到 `Removed` 才切走。
  - Turn 進行中、輸入框裡有字時，原本沒有 Stop 可以按。現在 turn 在跑就一定有 Stop。
- 跟 [ui.md](ui.md) 寫的不一樣的地方，都還沒做：
  - 設定頁的列是自己排的，沒有用 GPUI Kit 的 `setting` 元件。搜尋只比對頁的標題，因為外框不知道頁裡面有什麼。
  - `edit_file` 的 diff 是自己畫的增減行，沒有用 GPUI Kit 的 `diff` 元件。那個元件是一整個檢視器，留給步驟 7 的 Review。
  - 輸入框打 `/` 還不會列出 Command；新 session 還不能選 agent 定義；模型選單沒有搜尋。
  - Models and accounts 那一頁沒有「新 session 的模型和強度」：輸入框記住上次選的，開新 session 時就用它。
  - 別的插件用 `insert` 交給輸入框的內容，現在直接接在文字後面，還沒有顯示成小卡片。
  - 版面的開關是文字，沒有圖示。
  - 後來做了的：agent 定義的選單、Models and accounts 的模型和強度。設定頁的列、對話裡的 diff 和文字的開關改成了 spec，見[視窗的外觀](#視窗的外觀)。
- 多出來的介面：`UiShell` 多了 `set_prefs`，因為設定頁不只在 `ui-shell` 裡；JS 插件的 Command 可以帶 `name`。
- 測試讀的是無障礙樹，看不到排版和顏色。所以另外把真的視窗畫成圖片看過一次：`cargo run -p mh-cli --example screens -- target/screens`，模型照劇本回答，畫出新的 session、對話、核准卡片、排著的訊息和四頁設定。版面是對的，沒有重疊或被切掉的字。看到的小毛病還沒修：列跟列之間的空白偏大，設定頁導覽的字是置中的。沒有對著 mockup 一項一項比，也沒有在螢幕上開過這一版真的 `mh`。
- 沒有在 Linux 上跑這一版的 `ci/check.sh`。

## 7. 工作區和終端機

Review、Files 和終端機三塊面板，以及它們需要的兩個可遠端 contract：`WorkspaceService` 和 `TerminalService`。另外讓 `remote` 的視窗能切換要看的機器。

規格：[workspace.md](workspace.md)、[remote.md](remote.md)、[ui.md](ui.md)

開工先做[終端機的元件、影子 git 目錄的快照](#開工前的實驗)兩個實驗，再照 [contracts.md](contracts.md#rpc-的巨集) 的規則寫 RPC 的巨集。

範圍：`contracts/workspace`、`contracts/terminal`、`contracts/remote`、`contracts/session`、`contracts/agent`、`crates/fs-confine`、`tool-fs`、`agent-default`、`workspace-git`、`terminal-pty`、`rpc-server`、`rpc-client`、`ui-review`、`ui-files`、`ui-terminal`、`ui-chat`、`ui-sessions`、`ui-status`。

完成條件：

- [x] Review 面板列出未提交的修改和整個分支的修改，內容跟 `git diff` 一致。工作目錄不是 git repo 時顯示說明，不出錯。
- [x] 「上一個 turn」的範圍包含 `shell` 改的檔案。記快照之後，使用者的 `.git` 裡沒有多出 ref、物件，index 也沒有變。
- [x] 還原一個檔案和還原一段 hunk 之後，內容跟修改之前一致。Commit 只包含選的檔案。
- [x] Review 裡的行內留言跟下一則訊息一起送出，模型收到檔案、行號和留言。
- [x] Files 面板能瀏覽目錄和讀檔。`cwd` 以外的路徑、經過 symlink 離開 `cwd` 的路徑和 mh 自己的目錄被拒絕，跟 `tool-fs` 用的是同一套檢查。
- [x] 在輸入框打 `@` 列出名稱相符的檔案，照 `.gitignore` 略過。
- [x] 新 session 選了新的 worktree 時，agent 開出一個 worktree 和新的分支，session 在那裡跑，清單把它歸在原本的 repo 底下。
- [x] 終端機在 `desktop` 和 `remote` 都能用：打字、改大小、跑全螢幕的程式。斷線重連後畫面接得上，shell 沒有被關掉。
- [x] Server 沒有匯出 `workspace.service` 或 `terminal.service` 時，對應的面板顯示說明，其他功能照常。
- [x] 在 `remote` 的視窗切到另一台 server：清單換成那一台的，原本那一台上的 turn 繼續跑；切回來時對話沒有缺少也沒有重複。
- [x] Mac 上的 client 對 Linux 上的 server 用過檔案、Review 和終端機。

2026-12-31 的結果：

- 每一項都由測試檢查，用的是真的插件、真的 `git`、真的 shell 和假的模型。
  - Agent 這一端：`crates/mh-cli/tests/workspace.rs`（檔案、三種範圍、還原、commit、worktree、`watch`，以及記快照前後使用者的 `.git` 逐檔比對）和 `plugins/terminal-pty/tests/shell.rs`。
  - 經過 RPC：`tests/remote_files.rs`，連線可以切斷。終端機斷線時打的字不會補送，重連後收到一份新的快照，shell 是同一個；斷線期間被關掉的終端機，訂閱會結束。
  - 視窗：`tests/gui_review.rs`、`gui_files.rs`、`gui_terminal.rs` 和 `gui_servers.rs`，一樣是沒有顯示伺服器的 gpui app。Review 的檔案和增減行數跟 `git diff --numstat` 比對過；行內留言送出後，檢查的是模型收到的請求裡有 `a.txt:2-2: …`。
  - 切換機器：`tests/remote.rs` 的 `a_switch_to_another_server` 檢查事件的順序和對話的完整，`gui_servers.rs` 檢查視窗：清單換掉、原本那一台的 turn 跑完、切回來對話只有一份、沒送出的草稿還在。
- 最後一項是這樣做的：在這台 Mac 的 OrbStack 裡用 `rust:1.100` 的容器（Linux，aarch64）編出不含視窗的 `mh`，跑內建的 `server`，把埠轉到本機。Mac 這一端跑兩個平常不跑的測試：`remote_files.rs` 的 `a_server_on_another_machine`（`rpc-client` 直接用三個 Service）和 `gui_servers.rs` 的 `a_window_for_a_server_on_another_machine`（視窗讀檔、開終端機、在 Review 還原）。終端機裡的 `uname -s` 回答 `Linux`。兩個測試的註解寫了怎麼再跑一次。這是程式操作視窗，沒有人坐在視窗前面用過，也沒有試過 x86 的 Linux 或真的另一台機器。
- 順便在同一個容器裡跑了 Linux 上的測試，這是之前幾步一直沒做的：`mh-cli` 不含視窗的測試全部通過（包含 `workspace.rs`、`remote.rs`、`remote_files.rs`），`terminal-pty`、`workspace-git`、`fs-confine` 和三個 RPC 的 crate 也是。有兩件事只跟容器有關：用 root 跑時 `/bin/sh` 的提示字元是 `#`，等 `$` 的終端機測試要換成一般使用者才會過；容器沒有 init 時 `a_daemon` 會卡住，因為沒有人回收結束的行程，加 `--init` 就過。沒有在 Linux 上跑視窗的測試，也沒有跑整份 `ci/check.sh`。
- 打開 gpui-component 的 `syntect` 之後重量了 frame time：5,005 列時，回覆逐字進來第 95 百分位 6.54 毫秒，一次捲一列 5.58 毫秒，門檻 16 毫秒。
- 把視窗畫成圖片看過：`cargo run -p mh-cli --example screens -- target/screens` 多了 Review、Files 和 Worktrees 那一頁，底部有一個真的終端機。三欄的版面、檔案的增減行數、turn 結尾的「1 file changed」、終端機的字和程式碼的上色都是對的。Diff 打開的樣子、Connections 那一頁和新 session 的 worktree 選項沒有畫成圖片看過。
- 測試找到四個會傷到使用者的問題，都修了：
  - Session 清單的快照沒有開始的記號。斷線期間被刪掉的 session 如果在上一份快照之後變動過，重連後會一直留在清單上；切換機器時整份舊清單都會留著。現在重新訂閱的那一方補上 `Removed`，見 [remote.md](remote.md#切換機器)。
  - 工作目錄不是 repo、mh 自己的目錄又在它底下時（例如 session 開在家目錄），快照會把 session 的資料庫和快照自己都記進去。現在快照略過 mh 的目錄。
  - 核准請求如果在視窗訂閱之前就發出，卡片拿不到按鍵，Enter 沒有反應。打開一個正在等核准的 session 也一樣。現在歷史讀完時，還在等的那張卡片會拿到按鍵。
  - 底部面板原本預設打開，加了終端機之後對話只剩一半高。現在預設收合。
- 跟規格不一樣的地方：
  - RPC 的巨集是宣告式的 `remote_service!`，不是 `#[service(remote)]`，見 [contracts.md](contracts.md#rpc-的巨集)。
  - `Scope` 多了 `LastTurn`；`TermItem` 多了 `Resized`，`Snapshot` 帶著大小；`UiShell` 多了 `place`；`LinkChanged` 拆成連線名稱和 `LinkState`；`Connections` 的錯誤是 `ConnectionsError`。
  - `ui-chat` 現在 `require` `WorkspaceService`，因為 `@`、worktree 和 turn 結尾的檔案數都要問它。三份內建的 profile 都有人提供；自己的 profile 拿掉 `workspace-git` 的話，`ui-chat` 會停在 Pending。
  - 新 session 還沒有 session id，所以它的輸入框打 `@` 沒有清單。清單只能用滑鼠選，還不能用鍵盤。
  - Turn 結尾的檔案數只問兩種 turn：打開 session 時的最後一個，和看著的時候結束的。更早的 turn 沒有。
  - 被刪掉的 session 的快照在下次啟動時才清掉，不是刪除的當下。
  - 每次開視窗都從 `default` 那一台開始。
  - Review 的留言送出後直接接在輸入框的文字後面，跟[步驟 6](#6-視窗和對話) 的 `insert` 一樣還不是小卡片。Commit 的檔案是用每一列的按鈕勾選。
  - 回覆裡的程式碼有上色，圖片上看到了。Files 的內容和 diff 用同一個上色器，但沒有畫成圖片看過；終端機的 16 個 ANSI 顏色是固定的 xterm 色，淺色主題下白色的字看不清楚；方框字元的直線有縫，跟[實驗](#終端機的元件的結果)看到的一樣。
- 還沒解決、要決定的事：
  - 不是 macOS 時 `secondary` 是 Ctrl。`ui-shell` 在任何元件之前攔下自己的快捷鍵，所以終端機有焦點時 Ctrl-N、Ctrl-B、Ctrl-K 和 Ctrl-J 到不了 shell，Ctrl-J 還會把面板收起來。這台是 Mac，沒有遇到。
  - 工作目錄超過 50,000 個檔案時沒有快照，但每個 turn 還是會先數一次檔案。很大的目錄會讓第一個有副作用的呼叫等這一次。
  - 視窗內的通知蓋在右側欄的上面，錯誤的那一種不會自己消失。
- IME、滑鼠滾輪和真的螢幕上的終端機都沒有人試過。

## 8. Agent 的能力

對話裡還缺的能力：圖片、問使用者、計畫、子 agent、搜尋的 tool 和指示檔，以及歷史這一邊的壓縮、fork、還原檔案、搜尋內容和標題。

規格：[agent.md](agent.md)、[llm-auth.md](llm-auth.md)、[workspace.md](workspace.md)、[ui.md](ui.md)

開工先做[圖片輸入](#開工前的實驗)的實驗。

範圍：`contracts/agent`、`contracts/llm`、`contracts/tools`、`contracts/session`、`agent-default`、`approval-default`、`tools-core`、`llm-core` 和三個協定插件、`session-sqlite`、`tool-fs`、`tool-ask`、`tool-plan`、`tool-task`、`agent-instructions`、`workspace-git`、`cli-run`、`ui-chat`、`ui-sessions`、`ui-tasks`。

完成條件：

- [x] 貼上的圖片送到三種協定的模型，模型說得出圖片的內容。模型不收圖片時，`prompt` 回傳錯誤，不寫任何事件。
- [x] `ask_user` 的問題顯示成卡片，答案回到模型。Turn 在等答案時被取消，log 仍然符合[不變式](agent.md#log-的不變式)。
- [x] `Plan` 模式下有副作用的呼叫全部被拒絕。模型提出計畫之後，使用者選的模式生效，同一個 session 接著做。
- [x] 模型更新 todo 清單時，面板上的清單跟著變。
- [x] `task` 開出子 session；子 session 的核准請求在視窗裡看得到、答得了；父 turn 取消時子 session 一起結束。同一則回覆裡的兩個 `task` 同時跑。
- [x] `grep` 和 `glob` 受到跟 `read_file` 一樣的路徑限制。
- [x] 工作目錄和它上層的 `AGENTS.md` 會送給模型。檔案沒變時，第二個 turn 讀得到 prompt cache。
- [x] Context 超過門檻時自動壓縮：之後的請求從摘要開始，使用者仍然看得到完整的歷史。手動壓縮也一樣。
- [x] Fork 出來的 session 有分叉點之前的全部事件，兩邊之後互不影響。重送同一個 fork 請求不會多出一個 session。
- [x] 把檔案還原到某個 turn 之前，工作目錄跟當時的快照一致，包括 `shell` 改的檔案。還原本身可以復原。
- [x] 搜尋找得到舊 session 裡的一句話，點了結果會到那一則訊息。
- [x] 模型產生的標題取代第一則訊息的開頭；改過名的 session 不會被蓋掉。

2026-12-31 做完了，十二項條件都有測試。最後一次 `ci/check.sh` 是 435 個測試通過、0 個失敗、4 個平常不跑（兩個要另一台機器的 server，兩個是量測）。遠端協定的版本因為步驟 7 和 8 的修改改成了 `3`，session 資料庫的版本因為搜尋的索引改成了 `2`。每一項的做法、測了什麼和沒測什麼在下面，最新的在最上面。

整個步驟都沒做的：

- 沒有人坐在視窗前面用過這些功能。視窗的測試是程式讀 accessibility tree、點按鈕；畫面長什麼樣子只看過 `cargo run -p mh-cli --example screens` 拍的圖。
- 用真的模型試過的只有圖片和 `AGENTS.md`。問使用者、計畫、子 agent、壓縮和標題都只用照劇本回答的假模型測過，真的模型會不會好好用這些 tool、摘要和標題寫得好不好，都不知道。
- 使用者訊息上的「改了再送」、「正在寫摘要」的提示、搜尋結果裡把符合的字標出來，這三樣畫面上還沒有。

搜尋對話的內容：

- `SessionStore` 多了 `search`，`NewEvent` 多了 `text`；`AgentService` 多了 `search`，經過 RPC 的方法也加了；`UiShell` 多了 `show_message` 和 `shown_messages`。
- `session-sqlite` 的索引是 FTS5 的 trigram，跟事件在同一個交易裡寫入。少於三個字的詞索引查不了，改成逐段比對。
- `plugins/session-sqlite/tests/store.rs`：
  - 找得到詞、詞的一部分、不分大小寫、幾個詞不管順序、沒有空白的中文句子中間的詞和只有兩個字的詞。`%`、`_`、引號和 `OR`、`*` 都只是字，不是語法。
  - 片段是一行，圍著第一個符合的詞，長的文字前後有刪節號。分頁接得上。重開之後還在，刪掉的 session 找不到了。
  - 手寫一個版本 1 的資料庫，裡面是當時形狀的訊息：打開之後找得到舊的訊息，推理的摘要、tool 的參數和結果找不到，新寫的訊息進同一個索引，log 一筆都沒變。
- `crates/mh-cli/tests/search.rs`：結果由新到舊，每一筆指到的事件真的是那則 `UserMessage` 或 `AssistantMessage`；tool 的名字和參數找不到；一頁兩筆一路翻到底，跟一次拿全部一樣；fork 出來的 session 也找得到，封存的照樣找得到，刪掉的找不到；整個 app 重開之後結果相同。經過 RPC 在 `tests/remote.rs` 的 `a_search_from_far`。
- 視窗：`tests/gui_history.rs` 的 `a_sentence_of_long_ago`。一個比視窗高很多的舊對話，在清單的搜尋框打一個不在任何標題裡的詞，底下出現那則訊息；點了之後視窗打開那個 session，停在那一則訊息，不是對話的結尾。Session 已經在畫面上時，點另一筆結果也會捲過去。清空搜尋框之後結果消失。
- 量過一次（`cargo test -p session-sqlite --release -- --ignored --nocapture`，這台 Mac，十萬則各約 600 bytes 的訊息）：資料庫 117 MB；三個字以上的詞 0.1 到 2 ms；兩個字的詞有符合的時候 0.3 到 10 ms，完全沒有符合、要比對全部文字時 34 ms；刪一個 200 則訊息的 session 24 ms；替十萬則舊訊息補建索引 5 秒，這段時間 mh 還沒啟動完。
- 跟 [agent.md](agent.md#搜尋) 原本寫的不一樣、已經改回去的：查詢是「每個詞都要有」，不是一整句；游標不是 `seq`，是索引裡的位置。
- 找到並改掉的：session 清單的每一列高度不一樣（目錄那一列比較矮），而清單拿第一列的高度排所有的列，所以 session 的列一直互相蓋住 2 px。現在每一列一樣高。
- 沒有做的和沒有測的：
  - 索引存了一份訊息的文字，所以資料庫大約變成兩倍。沒有量過真的使用者的資料庫。
  - 每打一個字就問一次，沒有等使用者停下來；過時的回答會被丟掉。連到遠端的 server 時沒有量過這樣夠不夠快。
  - 「More messages」的按鈕（超過 50 筆時）沒有視窗的測試，分頁本身在 agent 那一端測過。
  - 換 server 之後重新搜尋，程式是這樣寫的，沒有測試。
  - 結果裡符合的字沒有標出來；點了之後那一則訊息捲到畫面的最上面，沒有另外標示是哪一則。
  - 壓縮的摘要、問題和回答、子 session 的任務說明不在索引裡，照規格只有使用者和模型的訊息。


還原檔案：

- `WorkspaceService` 多了 `restore`，做在 `workspace-git`，經過 RPC 的方法也加了。還原之前先把當下的工作目錄記成一個快照（ref 是 `refs/mh/<session>/saved/<tree>`），回傳的 `SnapshotId` 就是它。
- `crates/mh-cli/tests/workspace.rs` 的 `the_files_go_back_to_before_a_turn`：
  - 一個 turn 用 `shell` 改一個檔案、新增一個、刪一個、寫一個被 `.gitignore` 排除的，之後使用者自己又改了一個檔案。還原到那個 turn 之前：改過和刪掉的跟原本一樣，新增的沒了，使用者改的也回去了，被排除的沒動，`SinceTurn` 的修改是空的。
  - 用回傳的 id 再還原一次，全部回到還原之前；再用這一次回傳的 id，又回到 turn 之前。
  - 只讀檔案的 turn 沒有自己的快照：在還沒有任何快照時回傳 `NoScope`，之後有了就用它後面的第一個快照。
  - 不存在的和形狀不對的 `SnapshotId` 回傳 `NotFound`；session 正在跑 turn 時回傳 `Busy`，取消之後就可以。使用者自己的 `.git` 從頭到尾逐檔相同。
- 視窗：`tests/gui_history.rs` 的 `the_files_go_back_and_forth`。完成的 turn 的結尾有一顆「Restore files」，按了先列出會變的檔案，這時檔案還沒動；確認之後檔案回去，對話沒變，同一個地方變成 Undo，按了又回到還原之前。
- 跟 [workspace.md](workspace.md#還原檔案) 不一樣的地方：正在跑 turn 時的錯誤是 `WorkspaceError::Busy`，因為 `SessionBusy` 是 `AgentError` 的；按鈕在回覆的結尾，不在使用者的訊息上，因為 turn 的結尾本來就有一排動作。`ui-chat` 因此需要 `WorkspaceService`。
- 找到並改掉的：Review 的按鈕比較晚出現，會把同一排的按鈕往後推，點的那一下就落在別的按鈕上。現在它排在最後面。每個 turn 的 Fork 和還原的標籤也帶上那一則回覆的開頭，測試才分得出是哪一個 turn 的。
- 沒有測的：`restore` 經過 RPC（三個 Service 的其他方法在步驟 7 測過，這一個走的是同一個巨集）；很大的目錄還原要多久；Undo 只留在畫面上，重開視窗之後就沒有那顆按鈕了，快照還在。

Fork：

- `AgentService` 多了 `fork_session`，`SessionCreated` 多了 `forked_from`。做在 `agent-default`，經過 RPC 的方法也加了。
- `crates/mh-cli/tests/fork.rs`：
  - 只有 `TurnEnded` 的位置可以分叉，其他的 `seq` 回傳 `InvalidFork`。同一個請求重送得到同一個 session，同一個 key 配另一個位置是 `KeyConflict`。
  - 複製的事件內容跟原本一樣，`seq` 從 1 重新編；新的 session 記著它從哪個 session 的哪個 `seq` 來。之後兩邊各送一則訊息，模型各自只收到自己那一邊的歷史。
  - 原本的 session 有排過隊的輸入和一筆摘要時：排隊和取回的事件不複製，`UserMessage` 不再說它來自佇列，摘要涵蓋的 `seq` 跟著新的編號走，複製出來的 session 送給模型的還是「摘要加上它之後的訊息」。
- 視窗：`tests/gui_history.rs`。每個完成的 turn 的結尾有一顆 Fork，按了之後視窗顯示複製出來的 session，裡面只有分叉點之前的對話，接著送的訊息只到它自己。
- 這個測試找到一個死結：重送同一個 fork 請求時，程式握著狀態的鎖又去拿一次。改掉了。
- 還沒做的：使用者訊息上的「改了再送」（它就是在前一個 `TurnEnded` 分叉再送出，agent 這一端已經能做）；子 session 不能 fork，回傳 `SessionClosed`；複製過去的事件時間是複製的當下，所以複製出來的對話裡「想了幾秒」和 turn 花的時間都是 0；複製過去的推理區塊 provider 還收不收，沒有用真的模型試。

標題：

- `crates/mh-cli/tests/titles.rs`：設了 `small_model` 時，第一個 turn 完成之後有一次給小模型的呼叫，它讀到第一則訊息和第一則回覆、沒有 tool；回覆的第一行去掉引號和句點之後成為標題，log 多一筆來源是模型的 `SessionRenamed`。第二個 turn 不再問。使用者先改過名的 session 不問模型；呼叫失敗時標題還是第一則訊息的開頭，也不重試；沒有設 `small_model` 時什麼都不做。
- 子 session 不產生標題。產生標題的呼叫跟下一個 turn 同時進行，不擋住排著的輸入。
- 沒有用真的模型看過標題寫得好不好。

壓縮：

- `Compacted` 現在帶著摘要和它涵蓋到的 `seq`。`agent-default` 從最新的一筆開始組訊息；`AgentService` 多了 `compact`；`[plugin.agent-default]` 多了 `small_model`，是 `agent-default` 的第一個設定。
- `crates/mh-cli/tests/compact.rs`：
  - 自動：模型回報的 input 超過 context 上限的 80% 之後，下一次呼叫之前先有一次產生摘要的呼叫，它收到完整的歷史、沒有 tool、最後一則是要求寫摘要的訊息。之後的請求只有一則摘要；下一個 turn 再壓一次時，新的摘要是從舊的摘要加上後來的訊息做的。Log 一筆都沒少，第一筆 `Compacted` 涵蓋到那個 tool 結果為止。
  - 手動：沒有東西可以壓時不呼叫模型；模型失敗時回傳錯誤、不寫 `Compacted`；成功之後下一個 turn 從摘要開始；馬上再壓一次是沒事；turn 進行中回傳 `SessionBusy`。
- 視窗：`tests/gui_plan.rs` 的 `a_summary_for_the_model`。指令清單多了「Summarise the conversation for the model」，執行之後對話多一條分隔線，前面的訊息都還在畫面上，下一個請求只有摘要和新的訊息。
- 沒有測的：`small_model` 真的被拿去用（測試裡沒有設）；`compact` 經過 RPC；真的模型寫出來的摘要夠不夠接著做事；自動壓縮時產生摘要的呼叫失敗之後 turn 照常繼續（程式是這樣寫的，但測試只測了手動的那一條）。
- 視窗還沒有顯示「正在寫摘要」。手動壓縮要等一次模型呼叫，這段時間畫面沒有變化。

子 agent：

- 新的插件 `tool-task` 註冊 `task` 和只能讀的 agent 定義 `explore`，加進了內建的 `desktop` 和 `server`。`ToolDef` 多了 `concurrent`；`agent-default` 把一則回覆裡相鄰的、能並發的呼叫一起執行，結果照完成的順序寫入。
- `crates/mh-cli/tests/tasks.rs`：
  - 同一則回覆的兩個 `task` 各開一個子 session，兩個同時在 `Running`；先做完的那一個，結果先寫進 log。子 session 的工作目錄和模型跟父 session 一樣。
  - `explore` 呼叫 `write_file` 得到「沒有這個 tool」；子 session 裡呼叫 `task` 得到錯誤；不存在的 agent 定義和空的任務也是錯誤，不開 session。
  - 子 session 的核准請求在它自己的 log 裡，它的狀態是 `WaitingApproval`，父 session 還是 `Running`；核准之後命令執行，回覆成為父 session 那個呼叫的結果。
  - 父 turn 被取消時，還在跑的子 session 一起以取消結束，父 session 的 log 有兩筆 `ChildSessionEnded`，三份 log 都符合不變式。
- `tests/gui_tasks.rs`：清單上子 session 排在父 session 底下，兩列都標著在等使用者；點進子 session 看得到請求，按了核准之後命令執行；回到父 session 看得到它接著做完；Tasks 面板上那個任務從「在等你」變成「完成」。
- 跟 [agent.md](agent.md#子-agent) 的差別：子 session 沒有自己的模型時用父 session 的模型，這一條做在 `agent-default` 裡，不在 `tool-task` 裡，所以所有的子 session 都一樣。「只有一層」是 `tool-task` 記住自己開的 session 來擋的。
- 沒有測的：子 session 拿到同一份 `AGENTS.md`（它的 `cwd` 一樣，走的是同一段程式）；真的模型會不會好好用 `task`。

計畫（這一項和下一項也做完了）：

- 新的插件 `tool-plan` 註冊 `update_plan` 和 `propose_plan`，並在 `Plan` 模式下替每個請求的尾端加一段說明；`context.build` 因此多帶 session 當時的模式。新的插件 `ui-tasks` 在右側欄顯示計畫和子任務。兩個都加進了內建的 profile。
- `crates/mh-cli/tests/plan.rs`：`Plan` 模式下 `write_file` 和 `shell` 都被拒絕，沒有人被問，模型讀到原因；`propose_plan` 是一個有三個選項的問題；使用者選「開始、不問檔案的修改」之後，log 多一筆 `ModeChanged`，同一個 turn 裡的 `write_file` 直接執行，請求的尾端不再有計畫模式的說明。使用者說還缺什麼、或選繼續計畫時，模式不變，修改照樣被拒絕。
- `tests/gui_plan.rs`：模式選單多了 Plan；計畫顯示成問題卡片，點了選項之後輸入框底下的模式跟著變；Tasks 面板的三個步驟跟著模型的兩次 `update_plan` 從「進行中、待辦、待辦」變成「完成、完成、進行中」；新的 session 沒有計畫。
- `update_plan` 多一條 spec 沒寫的規則：同時只能有一個步驟在進行中，不然回傳錯誤。面板只認 tool 會接受的參數，被拒絕的呼叫不改變畫面上的計畫。

問使用者：

- `agent-default` 提供 `Questions`，做法跟 `Approvals` 一樣；新的插件 `tool-ask` 註冊 `ask_user`，加進了內建的 `desktop` 和 `server`。
- `crates/mh-cli/tests/questions.rs`：單選、多選、自己寫和跳過四種回答各自回到模型；等回答時清單上的狀態是 `WaitingAnswer`；不合的回答（沒有這個選項、單選卻選了兩個、空的）被拒絕；同一個回答重送沒事，不同的回答得到 `AlreadyAnswered`。Turn 在等回答時被取消，log 裡補上 `Skipped`，測試用的不變式檢查多了「每個問題都有回答」這一條。
- 經過 RPC 在 `tests/remote.rs` 的 `a_question_from_far`；視窗在 `tests/gui_questions.rs`：四種回答都用卡片上的元件做，狀態列顯示在等使用者；`cli-run` 把一行輸入變成回答的規則有單元測試。
- 跟 [agent.md](agent.md#問使用者) 不一樣的地方：`QuestionAsked` 沒有帶發起它的 tool call，因為 `ToolCx` 裡沒有自己那個呼叫的 id；回答對不上時的錯誤是新的 `AlreadyAnswered`，不是 `AlreadyResolved`，因為後者帶的是核准的答案。卡片是自己排的，沒有用 GPUI Kit 的 `questionnaire`。
- `cli-run` 在真的終端機上問問題這一段沒有人試過，測試裡的 stdin 不是 TTY。

搜尋的 tool：

- `grep` 和 `glob` 在 `plugins/tool-fs/src/search.rs`，測試在同一個檔案。每個檔案都用 `read_file` 的那個 `Confine` 打開，所以 `..`、絕對路徑、經過 symlink 離開的路徑和 mh 自己的目錄都被拒絕；走訪目錄時不跟著 symlink 走。`.gitignore` 略過的、`.git` 裡的和二進位檔不搜尋，不是 repo 時 `.gitignore` 照樣有效。
- `grep` 最多回傳 1,000 行、每行 300 個字，`glob` 最多 2,000 個檔名，超過時最後一行說明。再長的輸出由 `tools-core` 原本的上限處理。
- 用的是 `ignore`、`regex` 和 `globset` 三個 crate，本來就在 `Cargo.lock` 裡。使用者全域的 gitignore 也會生效。

指示檔：

- 新的插件 `agent-instructions`，加進了內建的 `desktop` 和 `server`。`context.build` 因此多帶 session 的 `cwd`。
- `crates/mh-cli/tests/instructions.rs`：設定目錄、repo 根目錄和工作目錄三份 `AGENTS.md` 照這個順序成為請求的第一則訊息；第二個 turn 的請求以第一個 turn 的訊息開頭，一個位元組都沒變；檔案改了之後下一個請求讀到新的；log 裡沒有這則訊息。不在 repo 裡時只讀 `cwd` 那一層，在插件自己的測試裡。
- 真的模型：`AGENTS.md` 約 16 KB，裡面有一個只有它知道的詞。用真的 `mh run` 走 OpenCode Go，`gpt-5.6-luna`、`claude-haiku-5-5` 和 `kimi-k3.2-flash` 都答得出那個詞；同一個 session 的第二個 turn，三個模型回報的 cached token 分別是 5,265、7,560 和 5,632，幾乎是整個 input。
- 子 session 拿到同一份這一點沒有另外測。

圖片：

- Agent 這一端在 `crates/mh-cli/tests/images.rs`：圖片跟著訊息到模型、寫進 log、可以排隊；模型不收的種類、不是圖片的內容、超過 4 MB、不收圖片的模型都在寫入之前被拒絕，log 沒有變，模型沒有被呼叫。Session 換到不收圖片的模型之後，歷史裡的圖片變成一行說明。
- 三個協定插件送出的 JSON 跟[實驗](#圖片輸入的結果)裡模型收下的一樣，各有一個單元測試。
- 真的模型：`mh run` 多了 `--image`。用真的 `mh` 走 OpenCode Go，把同一張色塊圖送給 `kimi-k3.2-flash`（Chat Completions）、`claude-haiku-5-5`（Messages）和 `gpt-5.6-luna`（Responses），三個都答出左紅右藍。
- 視窗在 `tests/gui_images.rs`：貼上的圖片成為輸入框上面的一塊、可以拿掉；模型不收時，送出之前就有一行說明；送出後模型收到的位元組跟貼上的一樣；只有圖片、沒有文字的訊息也送得出去。拖進來的檔案走同一段程式，但測試只做了貼上。
- 「貼上」和「真的模型」是分兩半驗證的：視窗用假的模型，真的模型用命令列。沒有人在視窗裡貼一張圖給真的模型。
- 跟 [agent.md](agent.md#圖片) 原本寫的不一樣：`ModelInfo::images` 是一串 media type，不是 `bool`；media type 由 agent 從內容判斷。
- 還沒做：等著送出的圖片不存進[視窗的狀態](ui.md#視窗的設定和狀態)，關掉視窗就沒了；對話裡的圖片是縮圖，不能點開放大。

## 視窗的外觀

步驟 6 到 8 做完時，功能都在，但視窗用的是 GPUI Kit 預設的樣子，跟 [mockup](mockups/README.md) 看起來是兩個設計。2026-12-31 照著 mockup 重做了外觀。

規格：[ui.md](ui.md#外觀)

範圍：`crates/ui-native-api` 的 `look`、`contracts/ui` 和全部九個 `ui-*` 插件。Agent 那一端只改了 `tool-plan` 三個選項的文字。

2026-12-31 的結果：

- 四張 mockup 上的東西大致都照著做了：標題列、側欄、對話的每一種列、核准和問題的卡片、輸入框、新的 session、Review、狀態列和設定。Mockup 沒畫的 Files、Tasks、終端機和其他設定頁用同一組元件。淺色和深色都有。
- 比對的方法：`cargo run -p mh-cli --example screens` 現在畫跟 mockup 一樣的內容，29 張，淺色和深色各一份，跟 mockup 放在一起看。Connections 那一頁和連到 server 時的新 session 要有 server 才畫得出來，用一次性的程式畫過。這樣找到幾個無障礙樹看不出來的問題，都修了：
  - Review 的工具列在預設的寬度下放不下，Commit 被切掉一半。
  - 檔案裡有很長的一行時，第一段的 Revert hunk 跑到看得到的範圍外面。
  - 搜尋時，對話裡的結果跟清單中間空了一大塊。
- 為了對上 mockup，補了幾個原本就在 spec 裡、但還沒做的東西：新 session 選 agent 定義和機器、Models and accounts 的模型和強度。另外多了：在某個目錄開新的 session、狀態列的圓點、分頁上的數目。
- 測試：全部通過。原本找舊的按鈕名稱的測試改成新的；新的行為在 `tests/gui.rs`、`gui_review.rs`、`gui_files.rs` 和 `gui_servers.rs`。兩個地方是測試找到的：螢幕報讀器原本聽不到新 session 選了哪個目錄，也聽不到設定頁在講哪一台機器。
- 電腦忙的時候，`the_model_and_the_mode_of_a_session` 失敗過兩次。查出兩個問題，重做之前就都有了：
  - 視窗的：agent 還沒說它有哪些模型之前就打開模型選單，裡面只有預設的那一個，而且開著的時候不會再變。現在選單等到有答案才能按。測試是 `gui.rs` 的 `the_menus_wait_for_their_items`。
  - 測試的：回覆已經在畫面上，但 turn 還在收尾，這時換模型會照 spec 被拒絕。測試現在先等 turn 結束。把收尾拖慢 1.5 秒，原本的步驟一定失敗，現在的會通過。
- 平常不跑的兩個「另一台機器的 server」測試也改成新的畫面，對著同一台 Mac 上另外跑的 `mh --profile server` 跑過，沒有再對著 Linux 跑一次。
- 對話有 5,004 列時，frame time 第 95 百分位：回覆逐字進來 6.28 毫秒，一次捲一列 5.69 毫秒，門檻 16 毫秒。量的是 release build，在 macOS 上。
- Mockup 上有、還沒有功能的，畫面上就沒有：「改了再送」、改檔卡片的行號、設定頁上模型清單的時間。輸入框打 `/` 列出 Command 那時候也沒有，後來在[指令清單](#指令清單)補上。Review 一次只顯示一個檔案，而且有新舊兩欄行號，因為 `diff` 元件是這樣。
- 沒有在螢幕上開過這一版真的 `mh`，也沒有在 Linux 上看過。圖片用的是同一個 renderer，但沒有視窗，所以標題列裡紅黃綠三顆按鈕的位置、拖標題列移動視窗，都還沒有人看過。

## 指令清單

視窗的外觀做完時，mockup 上還有一樣沒有功能：輸入框打 `/` 不會列出 Command。2026-12-31 補上。

規格：[輸入框](ui.md#ui-chat-的輸入框)、[UiShell 多出來的方法](ui.md#ui-插件互相不認識要配合時透過-uishell)

範圍：`contracts/ui`、`ui-shell`、`ui-chat`。

2026-12-31 的結果：

- 輸入框打 `/` 在輸入框上面列出 Command，跟 `secondary-shift-p` 是同一份清單、同一個順序，也帶著使用者自己改過的快捷鍵。上下鍵移動，Enter 或滑鼠執行，Esc 收起；執行或收起之後，`/` 和後面的文字一起從輸入框消失。新 session 的輸入框也一樣：`@` 在那裡沒有清單，`/` 有。
- 一個詞都不符合時不是清單，那一行照原樣是一則訊息。
- 多出來的介面：`UiShell` 多了 `commands()` 和 `run_command(id)`。`ui-shell` 把合併後的清單放進一個 watch，有改動就送一份全新的；執行由它做，跟清單上點一下走同一條路。`ui-chat` 不知道是哪個插件提供的。
- 測試：`crates/mh-cli/tests/gui.rs` 的 `a_command_after_a_slash`。
  - 新的 session 打 `/open the set` 列出「Open the settings」，點了打開設定頁，文字跟著不見；`/etc/hosts` 沒有符合的 Command，Enter 把它當訊息送出去。
  - 在 session 裡打 `/summ` 列出 `ui-chat` 的摘要 Command，Enter 之後壓縮，下一個請求只有摘要和新的訊息。
  - `/plugin ui-t` 列出 `host-admin` 的兩個 Command，按下鍵一次之後執行的是清單上的第二個，第一個的插件沒有被動到。測試從畫面上讀出哪一個是第二個，所以不看主機或啟動順序。
  - Esc 把清單和文字一起收掉。
  - `plugins/ui-chat` 的單元測試檢查什麼算 `/` 之後的查詢，以及哪些 Command 符合。
- 輸入框的提示文字改成 mockup 上的「`@` adds a file, / runs a command」，新 session 那一邊多了同一句。
- `cargo run -p mh-cli --example screens` 多畫一張 `slash`：清單在輸入框上面。這張圖沒有人看過，畫圖的是程式。
- 整份 `ci/check.sh` 在 macOS 的 dev shell 裡通過：451 個測試，0 個失敗，4 個平常不跑。
- 沒有測的：寫成 JS 插件的 Command 從 `/` 執行，以及遠端 server 上的 Command 從 `/` 執行（兩者走的是 Command 清單同一條 `invoke`，那一條在步驟 4、5、6 測過）；符合的 Command 超過 8 個時的最後一行；清單很長時的樣子。沒有在 Linux 上跑整份 `ci/check.sh`。

## 網頁搜尋

內建的 `desktop` 和 `server` 已加入 `tool-web`。OpenAI Responses 和 Anthropic Messages 可各自開啟原生搜尋。見[設定方式](profiles.md#網頁搜尋)。

## 下一階段提案：增強 agent 執行能力

見[執行計畫](execution.md)。A1 到 A3 已完成，見[背景命令（A1 到 A3）](#背景命令-a1-到-a3)。B 本機 stdio MCP 已實作。跨 turn 的子 agent 和長任務的上下文（C、D）還沒實作。

## 背景命令 A1 到 A3

2026-12-31 做完[執行計畫](execution.md)的 A1、A2、A3。預設行為沒有變：內建的 `desktop` 和 `server` 都沒有開 `[plugin.tool-shell] background`，`mh run` 也不提供背景工具，舊的 `shell` 照舊。

- A1：`tool-shell` 啟動 process 的方式抽成 `command::spawn`，前景和背景共用同一個 cwd、launcher 和核准過的命令。`command.rs` 的測試涵蓋啟動與退出狀態、同一個 process group 裡的子程序、塞滿 pipe、取消和等待退出；`jobs.rs` 的單元測試用 `Started` guard 驗證「已啟動、還沒回傳 id 就取消」；`tests/jobs.rs` 在 40 次自然退出和停止的競爭裡確認只有一個終態；`crates/mh-cli/tests/jobs.rs` 用真的 `workspace-direnv` 和 `ShellLaunch` 確認前景與背景都經過 direnv。限制寫在[背景命令](agent.md#背景命令)。
- A2：`contracts/tools` 多了 `ShellJobs`、job 的型別和 `session.deleted`；`tool-shell` 提供它並註冊 `shell_start`、`shell_jobs`、`shell_read`、`shell_stop`；`agent-default` 刪除 session 時發出 `session.deleted`；`tools-core` 也聽這個事件清掉截斷的輸出；`mh-cli` 把 profile 的設定和 `mh run` 的例外接上。
- A3：`rpc-protocol`、`rpc-server`、`rpc-client` 多了可選的 `tools.jobs`；`contracts/remote` 多了 `remote.services`（`ServicesWatch`）；`ui-tasks` 多了 Commands 區塊和 Stop；`ui-chat` 的 `shell_start`、`shell_stop`、`shell_read` 有 Show job；`UiShell` 多了 `show_job` 和 `shown_jobs`。

測試：

- `plugins/tool-shell/src/command.rs`、`plugins/tool-shell/src/jobs.rs`、`plugins/tool-shell/tests/jobs.rs`：生命週期、同組子程序、管線、取消、啟動失敗不佔名額、3/12 的上限、1 MiB 保留和 32 KiB 分頁、30 分鐘預設和 2 小時上限、停止與自然退出競爭、刪除 session、卸載 plugin、重啟標成 unknown、沒有設定時只有 `shell`、前景與背景的 launcher 和 cwd 相同。
- `crates/mh-cli/tests/jobs.rs`：用本機 Python 服務跨四個 turn 啟動、列出、讀取、停止並確認連接埠釋放；拒絕核准不留下命令；跨 session 和 fork 讀不到也停不了；turn 取消不停止工作、刪除 session 才停；工作自己結束不開新 turn；`explore` 沒有這四個工具；`workspace-direnv` 與 `ShellLaunch`；`mh run` 不提供啟動工具。
- `crates/mh-cli/tests/remote_jobs.rs`：斷線時命令繼續、重連先用 list 再從舊 cursor 讀回缺的輸出、斷線期間結束的工作重連看到退出原因、兩個 client 同時停止得到同一個終態、server 沒匯出 `tools.jobs` 時回 `not_exported`、`remote.services` 隨連線更新。
- `crates/mh-cli/tests/gui_jobs.rs`：desktop 和 remote 各一個視窗測試。模型核准後工作出現在 Commands，Show job 打開 Tasks 面板並標出它，agent 閒置時按 Stop 讓連接埠釋放，模型呼叫次數不變。
- 其他：`contracts/tools` 的規則測試確認前景 `shell` 的開頭規則不放行 `shell_start`；`rpc-protocol` 的 `JobError` 往返；`ui-tasks` 的 snapshot 保留 cursor 和輸出截尾。
- 最後一次 `ci/check.sh` 通過：529 個測試通過、0 個失敗、4 個平常不跑（含上述新測試和既有測試）。

實測平台：macOS 26（Darwin 25.6，arm64）的 dev shell，debug build。Linux 沒有跑。

還沒有測或還沒做的：

- 沒有在 Linux 上跑；process group、`ps` 和信號的行為只在 macOS 驗過。
- 沒有真的 `kill -9` 一個正在跑工作的 runtime 再啟動；未知狀態是用預先寫好的 `shell-jobs.json` 測的。
- 子程序用 `setsid` 離開 process group 時的限制只寫在文件，沒有自動測試。
- direnv 的整合測試沒有放被 `direnv allow` 的 `.envrc`，只確認命令有經過 direnv 的 launcher、cwd 相同（`DIRENV_IN_ENVRC`）。
- 沒有用真的模型試過模型會不會好好使用這四個工具；GUI 測試也沒有真的顯示伺服器，跟其他 GUI 測試一樣讀無障礙樹。
- 大輸出時的 GUI 更新頻率（每 250 毫秒讀一次，每次最多 32 KiB）沒有量過 frame time。

跟提案不一樣的地方：

- 本機的 `ShellJobs` 和它的型別放在 `contracts/tools`；遠端方法用 `rpc-protocol` 的 `remote_service!`，service 名稱是 `tools.jobs`。`contracts/remote` 多的是 `remote.services`（`ServicesWatch`）能力清單事件，不是 job 的 contract；協定版本仍是 `3`，能力靠 handshake 的 `mh-services` 廣告。
- `session.deleted` 是 `contracts/tools` 的通知事件，不是新的 Service。
- 啟動失敗也有一個已結束（`StartFailed`）的 job id，不佔執行名額，留在最近 10 個已結束的記錄裡；提案沒有明說失敗時回不回流。
- 重啟記錄 `shell-jobs.json` 存在資料目錄，只存 `JobInfo`，不存 pid；上次執行中或沒有結束原因的工作在啟動時標成 `ended` / `unknown`。
- `UiShell` 多了 `show_job` 和 `shown_jobs`，`ui-chat` 的 Show job 按鈕用它們跳轉。
- 設定是 `[plugin.tool-shell] background`（預設 `false`）；內建 profile 沒有開啟，要自己寫。`mh run` 就算 profile 開了也不提供。
- `tool-shell` 從 unit struct 變成有欄位的 struct，`ToolShell::default()` 等於舊行為。停止後等 shell 回收最多 10 秒，等不到只記 warning。
- `shell_start` 和 `shell_stop` 是 `Effect::Any`，`shell_jobs` 和 `shell_read` 是 `Effect::None`；`approval-default` 對 `shell_start` 仍然提供一條整個 tool 的記住規則，但不會沿用 `shell` 的命令開頭規則。
- `ui-tasks` 的背景命令區塊只在有工作時出現；`tools.jobs` 沒有匯出時整個不出現。`ui-chat` 的核准卡片對 `shell_start` 顯示「Run this command in the background?」和期限。


## 本機 MCP（B）

2027-01-01：`tool-mcp` 已實作。[設定、協定與測試](execution.md#b-接入-mcp-工具p0本機-stdio-已實作)。`crates/mh-cli/tests/mcp.rs` 用多個實際 stdio 程序驗證命名、核准、分頁、錯誤隔離、取消、逾時、卸載和不重送。沒有測第三方 MCP server 或 Linux。

## 手機遙控

2027-01-01：RC1～RC3 的程式與本機測試已完成。使用者回報手機遙控和本機 MCP 實測都能正常工作。`remote-web`、`tool-mcp` 都不改內建 profile，要[自行啟用](profiles.md#手機遙控)。

- [x] RC1 看得到：裝置配對與撤銷、VPN 上的 HTTPS、session 清單、對話和斷線重連。
- [x] RC2 能接手：關掉桌面視窗，手機能核准、回答、補指令和停止；兩端同時操作不重複處理。
- [x] RC3 能發起：手機選專案、開新任務，之後在電腦打開同一個 session。
- [ ] RC4 日常使用：QR Code、裝置管理、PWA 和手機輸入體驗。
- [ ] RC5 通知：等待核准、等待回答、完成和失敗，點通知回到對話。
- [ ] RC6 變更審閱：Git 狀態、diff、背景命令與有限的檔案瀏覽。

### P0 驗證

- macOS arm64：`ci/check.sh` 通過（610 項通過、0 失敗、4 忽略）。另跑 `cargo test --locked -p mh-cli --no-default-features --test mobile --test mcp`，無 GUI 的 11 項手機與 4 項 MCP 整合測試均通過。

- `crates/mh-cli/tests/mobile.rs`：本機 HTTP、SSE、SQLite、同一個 agent 和桌面 RPC，用腳本模型。核對兩端衝突、關閉 RPC 不停 turn、重連與游標超前、兩次遺失回應不重複執行、排隊與插話、停止舊 turn、未登入、撤銷、CSRF、目錄和模式限制。測試發現已開串流在等待中換成 symlink 可能漏出下一筆資料，已改成送每個事件前重驗並補回歸測試。
- `cargo build --locked -p mh-cli --bin mh` 後執行 `CHROMIUM=/path/to/chromium MH_BIN=target/debug/mh node --test js/mobile-web/smoke.test.mjs`（Node 22+、OpenSSL、jq）。兩項通過：模擬 API 測前端重連、草稿和重試；再用實際 `mh --no-directory --profile mobile`、臨時 HTTPS 代理、Chromium 手機尺寸、測試模型與 stdio 程序，從 CLI 配對、手機開任務、核准 MCP、收到結果直到撤銷。測試憑證只在臨時瀏覽器信任，沒有安裝系統服務。
- [真機驗收清單](remote-control.md#交付與驗收)：使用者已確認功能可用，未逐項記錄鎖屏、切網、同時操作、未授權與撤銷的結果。本次沒有 Linux 測試或手機長歷史重播的效能數據。

## 之後

這八步之後才考慮：描述式 UI、TUI、WASM 插件、JS binding 的巨集、插件自己宣告的 slot。

主流有、但[決定先不做](decisions.md#2026-12-30-重新設計-gui-之後)的：內建瀏覽器、排程、分割檢視和多視窗、語音、PR 和 CI 的整合。

對照時看到、還沒排進去的：釘選、把好幾台機器的 session 列在同一個清單、逐個 hunk 的 stage、通用的設定寫回。
