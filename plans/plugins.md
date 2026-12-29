# 插件形式

第一版有兩種插件：靜態連結的 Rust 插件，以及跑在 QuickJS 裡的 JS 或 TS 插件。兩者拿到的是同一組 primitive。

|  | Rust | JavaScript |
| --- | --- | --- |
| 載入 | 編進 binary，由 profile 依名稱啟用 | `js-host` 插件在執行期從目錄載入 |
| 熱重載 | 沒有；改完要重新編譯 | 有；dispose scope 後重新載入檔案 |
| 能做的事 | 全部 | Tool、事件 handler、命令、狀態列項目 |
| 不能做的事 | — | 畫面 view、提供 local contract |
| 隔離 | 沒有，跟核心同一個 process | 每個插件一條執行緒和一個 QuickJS runtime，有記憶體上限和執行時限 |
| 能呼叫的 Service | Manifest 宣告的 | Manifest 宣告的，由 host 在每次呼叫時檢查 |

## Rust 插件

- 每個插件是 `plugins/` 底下的一個 crate，匯出一個建構函式。它接收這個插件的設定區塊，回傳插件實例；設定不合法就回傳錯誤。
- `mh-cli` 用一張明確的表列出所有編進來的插件；不用連結期的自動註冊。
- 在執行期卸載一個 Rust 插件，是 dispose 它的 scope。程式碼仍在 binary 裡，可以再次啟用。

## JS 插件

- 引擎是 QuickJS-NG，透過 rquickjs 綁定。Rust 的 future 和 JS 的 Promise 可以互轉，所以 Service 呼叫在 JS 這邊是 `await`。
- 插件可以是 `.js` 或 `.ts`，是一個 ES module，預設匯出 `apply(ctx)`。每個插件在 `~/.config/mh/plugins/` 底下有自己的目錄。
- `js-host` 在載入 `.ts` 時把它轉成 JS。轉譯用 oxc，只去掉型別，不做型別檢查；結果快取在 cache 目錄。
- 型別定義放在 `js/types`，型別檢查交給編輯器。
- `import` 只能用相對路徑，而且不能離開插件自己的目錄。不解析 npm 套件；要用就先自己打包成單一檔案。
- 每個 JS 插件有自己的 OS 執行緒和自己的 QuickJS runtime。Host 和插件之間用 channel 傳訊息。
- `js-host` 是一個普通的 Rust 插件。它用 `ctx.child` 替每個 JS 插件開一個子 scope，JS 插件透過它使用 primitive。JS 的 `apply` 成功後，`js-host` 才[啟用這個子 scope](runtime-core.md#子-scope)。
- `js-host` 的 manifest 宣告 `ToolRegistry`、`AgentRegistry`、`UiRegistry`。JS 插件的 `requires` 只能是這三個的子集；寫了別的 key 就載入失敗，並指出是哪一個。這三個 Service 在 `desktop` 和 `server` 都有，所以同一個 JS 插件兩邊都能載入。
- 時限有兩種。同步執行的 CPU 時限由 interrupt handler 把關。Promise 的等待時限由 host 這邊計時，因為 interrupt handler 擋不住一個永遠不完成的 Promise。
- JS handler 的時限由 `js-host` 管，核心不設時限。攔截事件的 handler 逾時或丟出例外時，視為拒絕。Tool 的 `run` 逾時則回傳錯誤結果。
- 插件超過 CPU 時限或記憶體上限時，host 中止它，dispose 它的子 scope，並結束那條執行緒。其他插件不受影響。
- 熱重載：`js-host` 監看插件目錄，變動後等 300 毫秒再處理。新版先轉譯和解析，成功才換掉舊版；新版的 `apply` 失敗就重新載入舊版。

```ts
import type { Context, Manifest } from "mh";

export const manifest: Manifest = {
  name: "word-count",
  requires: ["tools"],
};

export default async function apply(ctx: Context) {
  const tools = ctx.require("tools");
  tools.register({
    name: "word_count",
    description: "Count words in a string",
    parameters: { text: "string" },
    sideEffect: false,
    run: async ({ text }: { text: string }) => text.split(/\s+/).length,
  });

  ctx.on("tool.before", (event) => event);
}
```

透過 `ctx` 註冊的東西在 scope 結束時自動撤回，JS 插件不需要自己寫清理。

## Programmatic tool calling

`ptc-quickjs` 讓模型寫一段 JavaScript，在裡面呼叫多個 tool，只把最後的結果送回模型。下面的做法和數值是建議，還沒確認。

- 它向 `ToolRegistry` 註冊一個 tool，叫 `run_script`，參數是一段 JS 程式碼。
- 每次執行開一個新的 QuickJS context，跑在自己的執行緒上，用完就丟。它跟 JS 插件用同一個引擎，但不共用 context。
- 腳本裡能用的只有 `tools.<名稱>(參數)` 和 `console.log`。沒有檔案、網路、計時器，也沒有 `ctx`。
- `tools` 底下只有這個 session 的 agent 定義允許的 tool，而且不含 `run_script` 自己。
- 腳本裡的每一次 tool 呼叫都照常經過 `tool.before` 和 `tool.after`。有副作用的呼叫一樣要核准，所以 `run_script` 本身宣告成沒有副作用。
- 被拒絕或失敗的呼叫會在腳本裡丟出例外，腳本可以自己接住。
- `ToolResult` 的內容是腳本的回傳值、`console.log` 的輸出，以及它呼叫過哪些 tool 的清單。
- 取消 turn 會中止腳本和它正在等的 tool 呼叫。

| 上限 | 建議值 | 超過時 |
| --- | --- | --- |
| 記憶體 | 64 MB | 中止腳本，回傳錯誤 |
| 同步執行的 CPU 時間 | 1 秒 | 中止腳本，回傳錯誤 |
| 整段腳本的時間 | 120 秒 | 中止腳本，回傳錯誤 |
| Tool 呼叫次數 | 50 次 | 下一次呼叫丟出例外 |
| 輸出大小 | 64 KB | 截斷，完整輸出存成檔案 |

完成條件，跟[里程碑的步驟 5](milestones.md#5-js-插件) 一起做：

- 一段腳本連續呼叫三個 tool，模型只收到一則 `ToolResult`。
- 腳本裡呼叫 shell tool 時會出現核准請求；拒絕後腳本收到例外。
- 無窮迴圈、超過呼叫次數、超過記憶體的腳本都會被中止，而且不影響其他 session。
