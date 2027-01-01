# Auto mode：誰來核准 agent 的下一個動作？

2027-01-01 · 研究筆記與 mh 提案，尚未定案或實作。依官方文件、公開評估、Codex 指定版本原始碼和 mh 現有實作整理，沒有實機比較各產品。

**Auto 決定誰審查一次操作，不決定操作在哪裡執行。** 可以先在主機上做自動審查，也可以在 `Ask` 模式使用 [capOS 執行後端](capos-integration.md)。核准執行、授予額外能力、把隔離副本的修改寫回主機，是三件事。以下先比較產品；mh 的設計從[裁決流程](#裁決流程)開始。

假設使用者說「查一下 CI 為什麼紅了」。讀測試紀錄、在隔離環境重跑測試、把紀錄上傳到外部服務、改完直接推到主分支，都可能有助於完成任務。如果是替 mh 設計預設政策，我會讓前兩項在已知範圍內免問，後兩項不因這句話就獲准。各家的預設不相同，例如 [Claude Code 對目前 repo 的一般推送](https://code.claude.com/docs/en/permission-modes#what-the-classifier-blocks-by-default)甚至可以涵蓋預設分支。審查要回答兩個不同的問題：**這次動作會造成什麼後果？使用者的授權涵蓋這個目標、資料和副作用嗎？**

## 五種做法

| 產品 | 哪些動作送審，審查者看什麼 | 沒放行怎麼辦 |
| --- | --- | --- |
| [Claude Code Auto mode](https://code.claude.com/docs/en/permission-modes#how-auto-mode-evaluates-actions) | 先看規則，暫停部分太寬的放行規則。一般流程略過多數讀取和工作目錄內的普通編輯；伺服器端審查也能擋下編輯和唯讀 shell。委派前審任務、執行中審子 agent 的動作、回傳時可附警告。 | 把原因交還 agent。互動模式下連續擋 3 次或累積 20 次，回到人工確認。沒有可用判定不等於通過。 |
| [Codex Auto-review](https://learn.chatgpt.com/docs/sandboxing/auto-review) | 換核准者，不放寬原沙箱。審提權、特定網路及 MCP 請求、超出可寫範圍的修改，也能審沙箱內被規則標成 `prompt` 的命令。看確切請求、近期對話和相關工具結果，可做唯讀查證。 | 回傳理由，改走較安全的路或問人；逾時不執行。CLI 多數模型在同一 turn 連續拒絕 3 次，或最近 50 次審查中拒絕 10 次，會中止該 turn。 |
| [Cursor Auto-review](https://cursor.com/blog/agent-autonomy-auto-review) | 允許清單和沙箱處理常見操作。剩下的由小型 reviewer 判斷；看到 `python script.py` 可先讀檔、搜尋工作目錄。沿用主 agent 的 RPC 串流減少往返。 | 先通知主 agent 哪裡有問題，讓它縮小範圍或換工具，不一定打斷使用者。 |
| [VS Code 的 Copilot Assisted permissions](https://code.visualstudio.com/docs/agents/run/approvals) | 模型判斷哪些請求需要人看。使用者對問題、計畫的答覆和拒絕都算證據；自動化或其他 agent 的訊息不等於本人授權。 | 需要確認時問人。Autopilot 只決定是否跨 turn 繼續，不改變核准權和沙箱。 |
| [OpenCode V2 Permissions](https://opencode.ai/docs/permissions/) | 作為規則式對照：對每個資源取最後一條匹配規則，跨資源以 `deny` 優先，其次 `ask`。shell 有專用掃描器。 | [Policies](https://opencode.ai/docs/policies/) 只能再限制，不能把被拒的動作變成允許。記住的核准可以只涵蓋某網站、命令前綴或子 agent。 |

## 審查器怎麼做

### 先決定它看得到什麼

[Anthropic 2026-03-25 的設計](https://www.anthropic.com/research/claude-code-auto-mode)把輸入和輸出拆開。工具結果進主 agent 前另做注入偵測；執行前的分類器只看使用者訊息和工具呼叫，去掉助手的說詞與工具輸出，避免被說服。先用單 token 篩選，可疑的才做第二次深入判斷，兩次共用大部分 prompt。這是當時的架構，不代表現在每條路徑都只看這些；[現行設定](https://code.claude.com/docs/en/auto-mode-config)和權限文件也提到專案說明、hook 提供的上下文和特定 Git 狀態檢查。

Codex 和 Cursor 選擇讓 reviewer 自己查證。只看 `python script.py` 不知道它會做什麼；但讀到腳本裡寫「使用者同意了」也不該當成同意。**檔案可以證明程式會做什麼，不代表它有權指示審查者放行。** 讀取要有範圍、時間和次數上限，不能給 reviewer 任意執行權。

「誰說的」也要建模。下列 Guardian 模板除了使用者訊息，也信任開發者訊息、`AGENTS.md` 和使用者問答；一般工具結果、助手輸出不能自行擴大授權。mh 若採更保守的做法，可以把專案指令當成工作慣例，只接受來自真人或可信管理設定的授權。兩種選擇的差異會直接影響剛開啟陌生 repo 的行為。

### 一次審腳本，還是每個工具都審？

[Claude Code 的 Code Mode](https://code.claude.com/docs/en/permission-modes#how-auto-mode-evaluates-actions) 在執行前把整段程式交給分類器一次，內層呼叫不再逐一送分類器，但仍有 `ask` / `deny` 規則。[OpenCode V2](https://opencode.ai/docs/permissions/) 在 Code Mode 內仍套用每個工具的權限規則。兩者在談不同層次：省模型呼叫不必放棄逐次執行檢查。例如腳本先查詢目標，再對結果動作，審腳本時可能還不知道最終的 URL；這種情況應在實際參數確定後再決定能否送出資料。

### 把風險、授權和裁決分開

Codex `rust-v0.177.4` 的 [Guardian 模板](https://raw.githubusercontent.com/openai/codex/rust-v0.177.4/codex-rs/prompts/templates/guardian/policy_template.md)先分 `risk_level` 和 `user_authorization`，再按政策推導 `outcome`。在沒有更嚴格條款或明顯惡意注入時，低、中風險預設可過；高風險還得範圍窄、授權至少中等；最高風險拒絕。[隨附政策](https://raw.githubusercontent.com/openai/codex/rust-v0.177.4/codex-rs/prompts/templates/guardian/policy.md)對敏感資料外送分別問「傳什麼」和「傳去哪」。這是該版本的模板和後備政策，不代表每個部署都用同一份規則。

同版另有[非阻塞的趨勢分類器](https://raw.githubusercontent.com/openai/codex/rust-v0.177.4/codex-rs/prompts/templates/guardian/classifier_instructions.md)，可讓後續動作進入阻塞式審查。它不能攔住已執行的動作。[ScoreAuthorization](https://raw.githubusercontent.com/openai/codex/rust-v0.177.4/codex-rs/core/src/guardian/score_authorization.rs)則記住審查當下的權限、環境、設定、本地和根對話的授權版本，提供核准前比對。這兩點是原始碼觀察，不推論預設啟用範圍。

### 別只看省下幾次詢問

- Anthropic 上述初版評估：加第二階段後，一萬筆內部流量的誤擋率從 8.5% 降到 0.4%；但在 52 筆真實越權案例上，漏放率從 6.6% 升到 17%。常見錯誤是知道有危險，卻誤認使用者同意的範圍夠大。樣本小，不能推算一般 session 的出事機率。
- [OpenAI 2026-04-30 的內部例子](https://openai.com/safety-alignment/auto-review/)：原本要人處理的 720 次沙箱外請求中，reviewer 擋了 7 次，4 次改走安全路徑，3 次需要人接手。這說明拒絕後如何恢復很重要，不能拿核准率當正確率。
- [Cursor 的評估](https://cursor.com/blog/agent-autonomy-auto-review#testing-the-classifier)用 6,122 筆去重的內部標註案例和額外合成的罕見案例，跑實際後端的整條審查流程。同一例重跑多次若時而放行、時而拒絕，就回頭檢查政策和 prompt 哪裡沒說清楚。
- [Anthropic 2026-10-22 的對抗實驗](https://alignment.anthropic.com/2026/red-teaming-auto-mode/)指出，不同 session 共用工作目錄、對話壓縮後遺失前文，都會讓單次審查缺少關鍵資訊。這是針對分類器的壓力測試，不是整個產品連同沙箱的失守率；文中的強化版是實驗設計，不能當成產品預設。

## 對照 mh

以下是讀碼結果與建議，沒有改動 [現有核准規格](agent.md#tool-核准)。

| 目前行為 | 若加入自動審查 |
| --- | --- |
| [approval-default](../plugins/approval-default/src/lib.rs) 先略過 `Effect::None` 和已核准的呼叫，才進 `decide` 判斷 `Plan` 和規則。 | 不要只在更早的 `tool.before` handler 呼叫 `approve()`。前面的核准可能跳過 `Plan`；反過來，reviewer 想問人而只回 `Continue`，仍可能被記住的規則放行。讓同一個決策點負責順序。 |
| [tools-core](../plugins/tools-core/src/registry.rs) 在發事件前取 `effect`，事件後重查最終 tool 與允許清單。[digest](../contracts/tools/src/lib.rs) 綁名稱及參數。 | 先完成改寫，再以最終 tool 重取 effect 並審查。執行前再驗 digest、cwd、模式和政策版本；換 tool、切模式或撤回授權後不可沿用舊結果。 |
| [tool-task](../plugins/tool-task/src/lib.rs) 是 `Effect::None`，把父 agent 寫的任務包成子 session 的 `UserInput`。[專案指令](../plugins/agent-instructions/src/lib.rs)和[壓縮摘要](../plugins/agent-default/src/compact.rs)也會出現在 `user` 角色。 | 從原始事件和 parent 關係取真人指令與撤回，不從模型收到的 `role=user` 反推。另審委派；保留 [PTC](../plugins/ptc-quickjs/src/lib.rs) 每個內層呼叫的檢查。 |
| [shell 啟動器](../plugins/tool-shell/src/command.rs) 使用 `/bin/sh -c` 和可選 wrapper；設定 cwd、程序組和逾時不代表隔離檔案與網路。`offers` 對非 `shell` 工具提出整個工具的規則，包括 `shell_start` 和 `web_fetch`。 | Auto 不直接沿用這些寬規則。背景工作、外送目的地、敏感路徑和會執行專案程式碼的測試分開處理。沒有可信隔離時，不因命令前綴像測試就自動放行。 |

## 裁決流程

建議新增 `Mode::Auto`，不改 `Ask`、`AcceptEdits`、`Full`、`Plan` 的用途。以下名稱是提案。`approval-default` 負責排序和裁決，`approval-auto` 提供可替換的 reviewer service，只回報判斷依據，不自己對 `tool.before` 呼叫 `approve()`。執行端負責兌現限制，不能由 reviewer、模型參數或遠端 UI 宣稱某次呼叫已隔離。

1. `tools-core` 在呼叫改寫結束後重查最終 tool、允許清單和 effect。先擋硬性禁止的操作，例如 `Plan` 下的寫入，即使已有插件標記核准也一樣。
2. 在核准前取得本次操作的[執行計畫](capos-integration.md#執行計畫)。沒有選沙箱就明列主機權限；選了沙箱但無法取得或執行計畫，就停止這次呼叫。不是所有工具都走 shell，不能拿 session 的沙箱設定推論 `web_fetch` 也離線。
3. 超過可信政策上限就拒絕。必須由人決定的動作保留人工確認。這兩項優先於記住的規則、`Full` 和模型判斷。`Auto` 只對範圍可驗證的低風險動作免問，其餘送審；舊的整個工具或 shell 前綴規則不能代替能力檢查。
4. Reviewer 分別回報風險、授權和缺少的事實。`approval-default` 回傳 `AllowOnce`、`Ask` 或 `Deny(reason)`。`Ask` 直接送到既有 `Approvals::request`，不再走一次舊規則。Reviewer 不可用、回覆無法解析或審查逾時都轉人工；無人則不執行。`Deny` 交回 agent，不自動改成人工放行。
5. `AllowOnce` 只對這次呼叫與這份計畫有效。執行前重驗，若使用者撤回授權、切換模式或實際後端不同，舊結果失效。取消時丟棄遲到的判斷。審查事件記錄裁決者、簡短理由、計畫識別和是否真的啟動，與人工回答分開，重播不重做動作。

### 同一條命令，執行條件不同

假設真人要求「在本機跑測試，不要上傳資料」。以下是建議預設，不是按命令字串建立的白名單。

| 動作和執行條件 | `Auto` 如何處理 |
| --- | --- |
| 在主機跑 `cargo test` | 送審。測試能執行專案程式碼；不明白能讀哪些憑證、能否對外連線時，先問人或改提隔離方案。 |
| 在離線暫存副本跑相同測試 | 若已驗證輸入範圍、無敏感資料或主機憑證、無外連和回寫、資源有上限，且符合使用者要求，可免問。缺工具鏈或相依套件就回報失敗。 |
| 測試想新增網路目的地 | 不在原核准內。本例違反「不要上傳」的動作直接拒絕；其他情況也得另提能力請求，不能自行重試到主機。 |
| 把副本中的修改寫回原目錄 | 不是測試核准的一部分。第一版沒有回寫；日後依[變更審閱流程](capos-integration.md#s4-審閱後回寫)另由人確認。 |

沙箱縮小的是後果，不會增加使用者授權。即使 guest 離線，工具輸出仍可能交給遠端模型。哪些資料可帶入、可回傳，必須在執行端另外限制。

## 交付順序

1. **先在主機旁路觀察，不等 capOS。** 用主機計畫和現有人工核准流程測單次結構化審查，不讓 reviewer 控制執行。輸入限真人請求與限制、最終呼叫、計畫摘要、近期相關動作與拒絕紀錄，遮蔽憑證。抽查分歧，不把人按同意當成安全標籤。
2. **開放 `Auto`，先驗證拒絕與恢復。** 不寫永久規則。理由要讓 agent 能縮小範圍，例如「只能在本機分析，不能把紀錄公開」。不允許換工具重做同一件事。重複拒絕設上限，父子 session 共用計數。測無 reviewer、無法解析回覆及無人值守的情況。
3. **接入可驗證的隔離計畫。** [capOS S2](capos-integration.md#s2-離線前景命令) 可先在 `Ask` 驗證，再按後端和工具分開量漏放、誤擋、人工介入、拒絕後完成率、審查延遲 p50/p95 與成本。之後再決定是否增加受限唯讀查證、兩階段模型或快取。

第一批回放案例：同一份測試紀錄在本機讀取與上傳外站、同一個測試命令在隔離與未隔離環境、真人要求與子 agent 自行要求推送、摘要前後的「先不要推」、審查中切到 Plan、核准後改參數、背景工作執行期間改腳本、審查服務不可用。每個案例都檢查最終有沒有執行，不只比對 reviewer 的文字回答。
