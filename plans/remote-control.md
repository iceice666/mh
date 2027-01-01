# Remote Control：手機遙控

2027-01-01 · RC1～RC3 已實作並通過本機整合測試，使用者回報實測可用。[設定和配對](profiles.md#手機遙控)。進度記在 [milestones.md](milestones.md#手機遙控)。RC1 到 RC3 是第一版；RC4 到 RC6 分別改善日常操作、通知和變更審閱。

手機和電腦看到的是同一個 session。離開電腦時不必交接控制權；回來也不用把對話同步回去。手機版優先讓人看出哪些任務在等自己、做出決定、交代下一件事，不照搬桌面的工作區。

## 兩條要走得通的路

1. **接手電腦上的任務。** 在桌面開始一個 turn，關掉視窗出門。手機透過 VPN 打開 Inbox，看 Agent 要執行的命令和工作目錄，允許一次或拒絕，回答問題，補一句「也跑一下整合測試」。可以等結果，也可以停止這個 turn。
2. **從手機開新任務。** 電腦只跑 daemon。手機選電腦上的專案，輸入「調查 CI 為什麼失敗，先不要修改」，送出。回到電腦打開同一個 session，看結果、繼續工作。

前提是電腦醒著、daemon 在跑、VPN 能連到這台電腦。關閉視窗和手機斷線都不會取消 turn；本計畫不提供喚醒電腦、雲端代跑或把執行中的 turn 搬到別的 process。

## 架構

```text
電腦上的 mh daemon
  AgentService ── session log、模型、工具、核准
    ├── rpc-server  ── WebSocket（本機）── mh --profile remote
    └── remote-web  ── HTTPS（VPN）────── 手機瀏覽器
                       JSON 請求、SSE 事件、靜態網頁
```

- [Daemon](profiles.md#daemon) 是唯一持有 session DB、執行 turn 的 process。沿用 `mh daemon start` 和 `mh --profile remote`。獨立的 `desktop` 與 daemon 不能同時開同一份 DB；改用 daemon 前先在原視窗結束工作。第一版不改直接執行 `mh` 的行為。
- 桌面繼續用[原本的 RPC](remote.md)。不改協定、匯出清單或 token，也不把桌面 RPC listener 開給 VPN。手機不需要能登入模型供應商、開 shell 或呼叫任意 Service。
- 新增 `plugins/remote-web/`，是 daemon 裡可選的 Rust 插件，直接 require `AgentService`。負責 Web listener、裝置認證、專案範圍、HTTP 路由、事件轉換和靜態資源。插件停止時關閉 listener 和事件串流，不取消 turn。
- 新增 `js/mobile-web/`，是手機瀏覽器用的前端，不在 `js-host` 執行。建置後由 `remote-web` 同源提供。先做手機網頁，RC4 再加 PWA；不用裝原生 app、註冊 mh 帳號或架設公網中繼。
- 第一版一支手機一次連一台電腦。模型、API key、工具與檔案都在電腦端。手機只有畫面需要的資料、草稿和裝置登入狀態，不維護另一份可獨立修改的 session log。

## 三個畫面

### Inbox

首頁按「需要你處理」、「執行中」、「最近失敗」、「最近完成」分組。`watch_sessions` 提供 `SessionInfo`，先列 `WaitingApproval` 和 `WaitingAnswer`，再列 `Running`，已結束的看 `outcome`。每張卡顯示專案、標題、狀態和時間。點進去才訂閱完整對話，不為了首頁對每個 session 重播歷史。

首頁也有「＋ 新任務」和全部 session 的入口。頁首一直看得到連到哪台機器、資料是否已經過期。首頁不提供略過內容的一鍵核准。

### 對話與控制

- 顯示專案、工作目錄和目前模式。對話串流更新；一般工具呼叫和長輸出預設收合，點開可看細節。需要決定的核准和問題不收合。
- 核准卡列出工具、完整參數或命令、工作目錄。只給「允許一次」和「拒絕」，拒絕可加原因。回答問題沿用 Agent 給的選項、單選／複選和文字輸入。
- 閒置時送出新訊息。執行時可選「插話」或「排隊」，送出後標明實際結果。停止按鈕針對畫面上的 `TurnId`，不能誤停下一個 turn。
- 斷線保留未送出的文字，標示正在重連，停用寫入操作。切換 session 時草稿分開放。恢復後以 daemon 的狀態決定要不要再顯示操作按鈕。

### 新任務

先選電腦上的專案，再選模型與模式，輸入第一則訊息。新的 session 一律用 `default`，沒有 Agent 的選單；模型可用預設值，模式只提供 Ask、Plan。列出最近使用、預先設定的專案，也可以在允許的根目錄內挑資料夾，不做通用檔案瀏覽器。

Daemon 沒有預設工作目錄。畫面在送出前列出實際路徑；後端確認專案和目錄仍然可用，明確把電腦端的 `cwd` 傳給 `create_session`。建立成功後才送第一則 `prompt`，桌面和手機都從同一份 session 清單看到它。

## Web API

以下是第一版的路由，前綴 `/api/v1`。所有 POST 使用 JSON、同源 Origin 和 `X-MH-Request: 1`，請求上限 1 MiB。只公開列出的操作，不接受任意 RPC 方法名稱。先沿用 [AgentService](agent.md#agentservice)，不為手機另做 agent loop 或要求變更 contract。

| 路由 | 對應的操作 |
| --- | --- |
| `POST /pair` | 唯一不需登入的 API。用一次性 `code` 換取待確認 Cookie 和 `challenge`；必須由電腦端確認 |
| `GET /sessions`、`GET /sessions/{id}` | `list_sessions` 取得清單；單筆摘要從可見的 session 清單取，不假設有 `get_session` |
| `GET /events` | SSE：`watch_sessions` 的初始清單和之後的變更 |
| `GET /sessions/{id}/events` | SSE：`subscribe(session, after)` 重播對話、補上等待中的請求、接收即時輸出 |
| `GET /projects` | 設定的專案和最近使用的目錄；選子目錄時在核准範圍內用 `list_directories` |
| `GET /models` | `list_models` |
| `POST /sessions` | `create_session`，帶 `SessionOpts` 和 `RequestKey` |
| `POST /sessions/{id}/prompt` | `prompt`，帶 `RequestKey` 和 `WhenBusy`；回傳 `TurnId` 或 `QueuedId` |
| `POST /sessions/{id}/respond` | `respond`，帶 `ApprovalId`，允許時 `remember` 必須是 `None` |
| `POST /sessions/{id}/answer` | `answer`，帶 `QuestionId` 和 `Reply` |
| `POST /sessions/{id}/cancel` | 先核對 `TurnId` 屬於這個 session，再 `cancel(turn)` |

實作限制：`/projects?path=…` 只列出範圍內目錄，建立時必須傳入畫面上的真實路徑。`/models` 回傳 ID 列表。排除 `creative` 及其 session；既有 Full 模式不接受手機 prompt。建立只收 `{key,cwd,model,mode}`：沒有 `agent` 時用 `default`，送了 `creative` 一律拒絕（舊的 client 帶 `agent` 也接受）。訊息只收 `{key,text,busy}`，兩個 key 是不同 UUID。核准只收 `{approval,allow,note?}`，由 server 組成一次性答覆。問答用 `{question,reply}`，停止用 `{turn}`。衝突時 409 帶回已知答案，手機不覆寫。草稿和待確認的操作暫存於分頁的 `sessionStorage`，不自動重送。關閉分頁前先核對結果。

清單 SSE 的第一個 `snapshot` 含完整可見清單，再以 `session` 或 `removed` 更新。對話 SSE 以 `?after=<seq>` 續接，`ready` 取代尚未完成的回覆；`reset` 清空後重播。既有的待處理卡保留到對應的答覆或結束事件為止，沒有歷史就從 0 重建。兩種串流都有心跳，送出事件前重驗裝置，對話還會重驗專案與 cwd。

回傳給手機的是顯示需要的欄位，不是整份內部事件或 provider 資料。首版先量長對話在手機重播的時間和記憶體，再決定是否要加歷史分頁或快照。

## 斷線、重送與兩端同時操作

以 [RPC 的失敗語意](remote.md#失敗語意)為準。手機不經 `rpc-client`，以下恢復工作由 Web 端負責。

| 情況 | 行為 |
| --- | --- |
| 鎖屏、切網路、VPN 暫斷 | 不取消 turn，不把離線操作放進送出佇列。網頁回到前景時確認連線，重新取得清單和目前的對話狀態 |
| 清單重連 | `watch_sessions` 沒有 `seq`。等初始快照完整再換掉舊清單，移除斷線期間消失的 session |
| 對話重連 | 從最後已套用的 durable `seq` 續訂，重複事件不重畫。即時輸出用新快照取代。沒有本地歷史或遇到 `CursorAhead` 時從頭重建，不只憑游標跳過舊事件 |
| 送出後沒收到回應 | `create_session` 和首則 `prompt` 各自有自己的 `RequestKey`。同一操作重試沿用原 key；已有 `SessionId` 就只重試訊息，不再開一個 session |
| 兩端回同一張核准卡 | 第一個有效回答生效。遇到 `AlreadyResolved` 顯示實際結果，不能覆蓋。問題也用原 `QuestionId` 對照最新事件，已回覆就收掉卡片 |
| 停止請求結果不明 | 不自動重送。重連後若原 turn 還在跑，由使用者決定是否再按一次 |

## 連線與授權

VPN 解決「連不連得到」，不等於這支手機有權讀對話或下指令。即使沒開 Terminal，能送 prompt 和核准工具的裝置也能讓電腦執行命令。

- 預設不啟用。目前只綁 loopback，由 VPN 內的 HTTPS reverse proxy 轉送，沒有直接對外的 TLS listener。設定不完整不退回公開監聽或明文遠端連線。
- RC1 就要有裝置認證和撤銷方式。由電腦端發起一次性、短效配對，確認新裝置後才建立獨立登入狀態。RC4 的 QR Code 只是簡化這個流程。永久憑證不放在 URL、配對碼、前端設定或 log 裡。
- 同源提供頁面和 API。使用 `Secure`、`HttpOnly`、`SameSite` Cookie，驗證寫入請求的 Origin 並防範 CSRF。所有資料路由和 SSE 都檢查登入狀態；撤銷裝置要讓既有串流失效。對話與工具輸出當作不可信內容顯示，不執行內嵌 HTML 或腳本。
- 專案與目錄範圍由 daemon 核對，清單、單筆讀取、事件和操作套用相同限制。檢查解析符號連結後的真實路徑，不能直接信任手機傳來的 `cwd` 或 ID。這是 Web 存取限制，不取代工具的授權或沙箱。
- 不提供 API key、Host／插件管理、永久授權、切換 Full Access、任意檔案下載或 Terminal。手機送出的操作沿用原有工具核准流程，不因來自 VPN 而放寬。

## 交付與驗收

| 階段 | 交付 | 驗收方式 |
| --- | --- | --- |
| RC1 看得到 | 插件、靜態網頁、HTTPS、基本配對與撤銷、清單、歷史、即時串流和重連 | 桌面開始任務，手機透過 VPN 看同一份進度。鎖屏、切網後能補回事件；未配對或已撤銷的裝置不能讀取 |
| RC2 能接手 | Inbox、核准、回答、送訊息、插話、排隊、停止、草稿與競爭處理 | 關掉桌面視窗，只靠手機把等待中的任務做完。兩端同時回答只有一份結果；停止舊 turn 不影響新 turn |
| RC3 能發起 | 專案與目錄選擇、模型、Ask／Plan、新 session 和首則訊息 | 只開 daemon，手機開新任務，桌面稍後能接手。模擬兩次請求各自遺失回應，不多開 session、不重複送訊息；拒絕範圍外目錄 |
| RC4 日常使用 | QR Code 配對、裝置管理介面、PWA 主畫面、深色模式、鍵盤、Markdown、圖片上傳與快速切換專案 | 從主畫面打開、切換專案、上傳圖片和撤銷另一支手機；撤銷不影響其他裝置 |
| RC5 通知 | 評估 Web Push 或現有通知服務的外部依賴、隱私及平台限制，再做等待核准、等待回答、完成和失敗通知 | 點通知進對應的 session，重新核對狀態；不開通知也能用完整 MVP |
| RC6 變更審閱 | Git 狀態、變更檔案、diff、背景命令和有限的檔案瀏覽；另評估 commit、restore 的確認與權限 | 手機能審閱本次工作。寫入操作結果不明時先重新讀取狀態，不自動重做。Terminal 不在這一階段內 |

RC3 的完成條件是兩條使用路徑都在真機走過，包含 VPN 斷線、桌面和手機同時操作，以及未授權請求。介面原型或假資料測試不能代替端到端驗收。
