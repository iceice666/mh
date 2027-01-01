# capOS 整合：讓 agent 在隔離環境執行命令（提案）

2027-01-01 · 尚未實作。先把 [capOS](https://github.com/iceice666/capOS/tree/c8c69c7ed589a2675eb69111dcec112389d08ae3) 當成可選的 `shell` 執行後端。以下以上游 `c8c69c7` 為對照，`sandbox-capos`、執行計畫和交付步驟是 mh 的建議設計，不是現有 API。

第一個要跑通的例子：使用者要 agent 在陌生 repo 驗證一段程式。mh 顯示「在離線 Linux VM 的暫存副本執行，不回寫」。命令讀得到本次選定的原始碼，可以產生測試檔，退出後主機工作目錄不變。下一次命令從新的輸入開始。映像裡沒有需要的工具、VM 無法啟動或超時，都明確回報，**不改在主機重跑**。

## 分工與範圍

| 問題 | 誰負責 |
| --- | --- |
| 使用者有沒有要求這次操作？ | `approval-default` 執行模式與政策；[Auto mode](auto-mode.md#裁決流程) 可請 reviewer 評估風險與授權。 |
| 這次能讀什麼、能寫到哪、能不能連網？ | 執行端依可信設定準備計畫，`sandbox-capos` 只能使用 capOS 確實能限制的能力。 |
| 能不能增加能力？ | 超出上限直接拒絕。上限內但未授予的能力另交真人，不從工具核准推導。 |
| 能不能把結果寫回主機？ | 第一版不能。後續以變更集另行審閱，在執行端驗證原始基準和授權後套用。 |

這兩個選項互相獨立：`Ask` 可以在 capOS 中執行，`Auto` 可以審主機命令。`Full` 不會關掉隔離或代替 capOS 核准。既有 profile 不改預設；使用者選定隔離後，缺插件、平台不支援或計畫失效都不能降級。若要切回主機，必須由真人明確切換並重新核准新呼叫，不能由 agent 改參數切換。

第一版只隔離 agent 的前景 `shell`，不是整個 mh。`tool-fs`、`tool-web`、模型請求、Git、插件程式碼和使用者的互動終端仍在原來的邊界；UI 應標示「這次 shell」而非「整個 session 已隔離」。要求隔離時，尚未支援的 `shell_start` 不對模型開放，執行端也要拒絕直接呼叫。子 agent 不能放寬父 session 的隔離要求；[PTC](../plugins/ptc-quickjs/src/lib.rs) 每個內層呼叫仍走同一個 registry。

## 上游有哪些入口

- [通用執行環境](https://github.com/iceice666/capOS/blob/c8c69c7ed589a2675eb69111dcec112389d08ae3/docs/general-purpose-execution.md)：直接 `capos exec` 每次啟動新的離線 Linux microVM，起始目錄是 `/work`。`--workspace` 是唯讀掛載；`--scratch` 讓 guest 在唯讀輸入上暫寫，退出丟棄；`--review` 才有匯出。**直接 exec 的掛載由呼叫者選擇**，不能假定專案 catalog 已替 mh 過濾輸入。
- 同一份文件的 `exec --app` 走專案請求、私人 catalog 和專案核准，可為特定 app 開放受限 HTTPS。`plan --app` 驗證該 app 的參數，但核准範圍仍是整份專案計畫。不能把它當成單一 tool call 的同意。
- [原生 shell](https://github.com/iceice666/capOS/blob/c8c69c7ed589a2675eb69111dcec112389d08ae3/docs/shell.md) 是 Apple Silicon macOS 上的互動式 shell；[Codex](https://github.com/iceice666/capOS/blob/c8c69c7ed589a2675eb69111dcec112389d08ae3/docs/codex.md) 與 Claude Code 又有各自的啟動流程。本 repo 的 [capos.toml](../capos.toml) 請求的是 `[codex]`，不是 mh；[.envrc](../.envrc) 的 `use capos` 也不表示 mh 執行的每條命令都在沙箱內。

**建議先接外部 CLI，再決定搬哪些程式碼。** 先用固定版 CLI 驗證命令、輸入、輸出與取消，避免讓所有 mh build 都需要 VM 工具鏈。若要搬入，優先抽出可測試的 host 介面（準備、啟動、取消、收據、審閱），CLI 和 mh 共用同一套政策與檢查。搬入前核對[上游授權條款](https://github.com/iceice666/capOS/blob/c8c69c7ed589a2675eb69111dcec112389d08ae3/LICENSE)、版本更新方式、helper 與映像的打包責任。不把特定 AI CLI 的登入與 profile 邏輯搬進 `mh-core`。

## 執行計畫

現在 [tools-core](../plugins/tools-core/src/registry.rs) 發 `tool.before`，核准後才執行 tool。[tool-shell](../plugins/tool-shell/src/lib.rs) 到 `run` 裡才發 [`ShellLaunch`](../contracts/tools/src/lib.rs)，可選一個 wrapper；[workspace-direnv](../plugins/workspace-direnv/src/lib.rs) 會在空位填 `direnv exec .`。這時才決定隔離已經太晚，核准者看不到真正的執行環境。

建議在 `contracts/tools` 增加本機執行後端介面，將可展示的 `ExecutionPlan` 和只有執行端持有的 `PreparedExecution` 分開。以下是流程，不要求所有工具依賴 capOS。

```text
改寫呼叫 → 重查最終 tool、effect、政策與允許清單
         → prepare → 計畫摘要交給人工或 Auto → 拒絕／取消：釋放準備資料
                                             → 核准一次：重驗 → 消耗 handle → 執行
```

- **準備**：由可信 profile 指定 `host` 或 `capos`。`prepare` 不跑專案程式、載入 `.envrc`、申請權限或啟動 guest。核准前若需製作快照，只能處理已獲讀取授權的輸入。`host` 路徑保留原有 direnv 行為並揭露啟動方式；`capos` 不串接主機 wrapper。使用可信的絕對執行檔路徑和最小環境，不接受專案提供的 PATH、VM 映像或 catalog 路徑。
- **摘要**：列出最後的命令、前景或背景、主機來源與 guest cwd 對應、可讀範圍、寫入去向、網路目的地、憑證可見性、資源上限、有效期限、後端與計畫 ID。未知能力不當成已禁止。只傳必要摘要，不把憑證、私人設定或整份快照送到模型或 client。
- **綁定**：原有 `ToolCall::digest()` 只有名稱與參數。另把 session、turn、call、cwd 與工作區身分、輸入快照、後端與執行檔／映像版本、實際能力、政策與真人授權版本綁到單次 handle。若使用 app，再綁上游完整計畫指紋與該次授權身分。這三件事不能互相取代：呼叫摘要、mh 執行計畫、capOS 專案授權。
- **啟動**：執行端重查呼叫與政策，執行同一份不可變輸入；若只能重新解析路徑而無法確認身分，就拒絕啟動。取消、逾時、卸載或重複提交不得重用 handle。不要讓核准後的 `ShellLaunch` 再換掉後端。啟動後如撤權，禁止新啟動並另行停止在跑的工作；撤權不代表 VM 已退出。
- **結果**：區分未啟動、guest 非零退出、逾時、取消、執行端錯誤與無法確認退出。事件記錄計畫 ID、後端、裁決和結果。guest 輸出是不可信文字，不是權限請求、退出證明或變更集收據。

## 交付順序與驗收

### S0. 確認平台與上游契約

只用不含機密的小型 fixture。依[上游建置說明](https://github.com/iceice666/capOS/blob/c8c69c7ed589a2675eb69111dcec112389d08ae3/README.md)分別記錄 Apple Silicon macOS 與有 KVM 的 Linux 上可用的 CLI、helper、libkrun、映像和工具鏈。先驗證 `uname`、工作目錄、暫存寫入、退出碼、空 stdin、大量輸出、逾時與中止。不要先假定 guest 有 Cargo、相依套件或與主機相同的 shell。

驗收：留下平台矩陣和可重跑的 smoke test。特別確認 helper 退出如何判斷；若 CLI 無法可靠分辨某個結果，標為未知或先補結構化介面。沒有虛擬化能力的 CI 要區分「未跑」和「通過」。

### S1. 先把核准綁到執行計畫

在 `contracts/tools`、`plugins/tools-core`、`plugins/approval-default`、`plugins/tool-shell` 做主機後端和假的受限後端。先讓人工請求帶摘要，與 Auto 共用流程。確認 `contracts/agent` 的核准事件、舊 session 重播及 `workspace-git` 快照時序。未開啟隔離的既有 profile 照常運作。

驗收：改寫換 tool、切到 `Plan`、替換 cwd、撤權、兩個並行呼叫、重送回答、等核准時取消、插件卸載。用記錄啟動次數的假後端確認：拒絕或失效為零次，核准一次最多啟動一次。缺少後端時主機啟動次數也必須是零。

### S2. 離線前景命令

新增可選 `plugins/sandbox-capos`，先接 `shell`。只提供一個經篩選的輸入目錄，不直接掛整個 repo。從可信允許範圍建立專用唯讀快照，排除私鑰、`.env`、`.git`、mh 資料與未核准的檔案；拒絕無法安全解析的連結和特殊檔案，限制大小與檔案數。不要把 `.gitignore` 當安全政策。無法確定輸入或輸出可交給模型時不自動放行。

例如以下是 **argv 示意**，不是把命令拼成主機 shell 字串。`<snapshot>` 由後端持有；guest 的固定程式先切到輸入目錄，再把原命令當成一個獨立參數傳入。第一版只支援能明確對應的 cwd。

```text
[<trusted-capos>, exec, --scratch, src=<snapshot>, --timeout, 120, --,
 /bin/sh, -c, 'cd /work/src && exec /bin/sh -c "$1"', mh, <command>]
```

- 主機不解譯 `<command>`，不允許模型插入 capOS 選項。若輸入唯讀改用 `--workspace`。明示暫存修改不會出現在下次 `read_file`。需要長久保留的編輯仍走原檔案工具與其核准流程。
- 上游直接執行的 `--timeout` 上限為 600 秒，與 [mh 前景上限](../plugins/tool-shell/src/command.rs) 不同。超出先拒絕並提示可用範圍，不靜默改值。mh 另外限制準備、啟動與清理的總時間。
- 預設等結束後讀結果。需要即時轉送再測 `--pipe`，分別排空輸出、限制保留量並處理控制字元。stderr 混有主機和 guest 內容，不從中辨識可信事件。取消須等待 helper 回收，無法確認就顯示未知並保留清理紀錄。

驗收：隔離副本能讀指定檔案、能暫寫但主機不變，下一次看不到暫寫。用假機密和本機測試服務驗證不可見、不能連出；確認主機 `.envrc` 沒跑。測空白與引號、輸出截斷、缺映像、超時及取消。分別在 `Ask` 和 `Auto` 驗證同一計畫，失敗不重跑。

### S3. 背景工作與遠端

沿用 [背景命令的生命週期](execution.md#a2-本機執行和工具) 和 [jobs](../plugins/tool-shell/src/jobs.rs)。先只支援有期限的離線工作，每個 job 持有自己的執行實例。它不是持久 VM，也不能保證主機可連上 guest 開的服務。沒有即時輸出和可靠停止能力之前，不開放 `shell_start`。

`contracts/remote`、`rpc-protocol` 與 RPC 插件協商可顯示的計畫和控制能力；執行端持有設定、handle 和工作。舊 client 無法展示必要的核准內容時，不提供該操作。`ui-chat`、`ui-tasks` 區分主機與隔離工作、有效期限和退出是否確認。

驗收：job id 交付前後取消、跨 turn 讀輸出、停止兩次、斷線重連、刪除 session、關閉 runtime、撤權及舊 client。不得重啟同一工作，不以 PID 猜測歸屬。停止 guest 與停止主機 CLI 分開驗證。

### S4. 審閱後回寫

這是另一種明確選用的執行計畫，不是讓 `--scratch` 自動寫回。使用 `--review … --defer`，不搭配 `--pipe`。成功且有修改才有變更集。現行 CLI 的收據在混合輸出中，`apply` 需要互動終端；在有可信結構化收據和確認介面前，保留 capOS 自己的人工審閱，不自動抓 stderr、代按同意或用 `latest` 猜測歸屬。

後續由 `ui-review` 顯示來源、基準、完整變更集 ID、差異與期限，與一般 Git diff 分開。只允許真人套用或丟棄。執行端核對 session、目標、整份基準、授權和收據；衝突、撤權或逾期不能覆蓋。沿用上游 24 小時有效期，過期不等於已刪除。變更集留在私人目錄，不寫進對話；若套用成功，重新整理 Git 狀態。

驗收：無變更、命令失敗、偽造收據文字、兩份並行結果、審閱期間主機修改、部分套用、重複套用、撤權重授、過期與清理。沒有可信收據時 mh 不得宣稱可套用。

### S5. 專案 app 與額外能力

視需求另接 `exec --app`。選擇的是已核准的入口和結構化參數，不把任意 shell 命令套上 app 名稱。執行前查驗專案、私人 catalog、完整指紋與目前授權。新增 HTTPS 目的地等要求需列出目的、會傳的內容和影響範圍。若要變更專案計畫，使用者必須在可信介面審閱整份計畫；mh 不自行執行 `approve`，也不把 Auto 的同意寫進 catalog。

驗收：只有一方允許網路、參數不符、超出上限、私人設定或映像更換、等待時撤權、舊 wrapper、撤銷再授權。新計畫一律重新審查；已送出的資料不能靠撤權收回。

## 何時決定是否搬入

S0 到 S2 用來回答三件事：每次冷啟動與快照成本是否可接受、CLI 能否可靠管理取消與退出、需要哪些結構化結果。若 CLI 足夠就維持外部後端；若不足，先在 capOS 補機器介面或抽共用 Rust crate，再評估納入 mh workspace。S3 到 S5 可各自延後，不能因後續功能未到位而放寬第一版的隔離。
