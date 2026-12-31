# 插件形式

第一版有兩種插件：靜態連結的 Rust 插件，以及跑在 QuickJS 裡的 JS 或 TS 插件。兩者拿到的是同一組 primitive，只有 `provide` 是 Rust 插件才有。

|  | Rust | JavaScript |
| --- | --- | --- |
| 載入 | 編進 binary，由 profile 依名稱啟用 | `js-host` 插件在執行期從目錄載入 |
| 熱重載 | 沒有；改完要重新編譯 | 有；dispose scope 後重新載入檔案 |
| 能做的事 | 全部 | Tool、事件 handler、agent 定義、命令、狀態列項目、底部面板 |
| 不能做的事 | — | 畫面 view、提供 local contract |
| 隔離 | 沒有，跟核心同一個 process | 每個插件一條執行緒和一個 QuickJS runtime，有記憶體上限和執行時限 |
| 能呼叫的 Service | Manifest 宣告的 | Manifest 宣告的，由 host 在每次呼叫時檢查 |

## Rust 插件

- 每個插件是 `plugins/` 底下的一個 crate，匯出一個建構函式。它接收這個插件的設定區塊，回傳插件實例；設定不合法就回傳錯誤。
- `mh-cli` 用一張明確的表列出所有編進來的插件；不用連結期的自動註冊。
- 在執行期卸載一個 Rust 插件，是 dispose 它的 scope。程式碼仍在 binary 裡，可以再次啟用。
- 執行期停用和啟用的入口是 `host-admin` 插件。它需要 `UiRegistry`，替每個插件註冊一個 Command，標題依目前的狀態是停用或啟用，執行時呼叫 `Runtime::disable` 或 `Runtime::enable`。
- 有些插件停用之後就沒有地方能再啟用：`host-admin` 自己、把 Command 送到使用者面前的 `ui-shell` 和 `rpc-server`，以及這三個直接或間接依賴的插件。`mh-cli` 在建構 `host-admin` 時依 profile 算出這張清單，它不替這些插件註冊 Command。
- `host-admin` 在 agent 那一端，所以 `remote` 的使用者看到的是 server 的插件。第一版沒有停用 remote client 自己插件的入口。

## JS 插件

- 引擎是 QuickJS-NG，透過 rquickjs 綁定。Rust 的 future 和 JS 的 Promise 可以互轉，所以 Service 呼叫在 JS 這邊是 `await`。
- 插件可以是 `.js` 或 `.ts`，是一個 ES module，預設匯出 `apply(ctx)`，另外匯出 `manifest`。每個插件在 `~/.config/mh/plugins/` 底下有自己的目錄，入口是裡面的 `index.ts` 或 `index.js`，兩個都有就載入失敗。目錄可以是 symlink，指到的地方有變動時也會重新載入。名稱以 `.` 開頭的目錄和 `node_modules` 跳過。
- 插件的名稱是 manifest 的 `name`，可以跟目錄不同名。兩個插件不能同名。
- `js-host` 在載入 `.ts` 時把它轉成 JS。轉譯用 oxc，只去掉型別，不做型別檢查。結果不快取：500 行的檔案在 release build 用不到 1 毫秒。oxc 釘在確切的版號，理由見[依賴規則](architecture.md#repository-結構)。
- 錯誤裡的行號是轉譯後的，跟 `.ts` 可能不同；語法錯誤的行號是原檔的。
- 型別定義是 `js/types/index.d.ts`，型別檢查交給編輯器。`js/types/tsconfig.json` 是可以複製到 `plugins` 目錄的範本，`js/examples` 有範例。
- Manifest 的 `api` 是這個插件用的 JS 介面版本，見[版本](contracts.md#版本)。
- `import` 只能用相對路徑，副檔名可以省略，而且路徑不能離開插件自己的目錄。不解析 npm 套件；要用就先自己打包成單一檔案。唯一的例外是 `mh` 這個模組，它由 `js-host` 提供。`import()` 只拿得到已經被一般 `import` 帶進來的檔案。
- 每個 JS 插件有自己的 OS 執行緒和自己的 QuickJS runtime。Host 和插件之間用 channel 傳訊息。這一層是 `crates/js-engine`，`ptc-quickjs` 也用它。
- `js-host` 是一個普通的 Rust 插件。它用 `ctx.child` 替每個 JS 插件開一個子 scope，JS 插件透過它使用 primitive。JS 的 `apply` 成功後，`js-host` 才[啟用這個子 scope](runtime-core.md#子-scope)。
- `js-host` 的 manifest 宣告 `ToolRegistry`、`AgentRegistry`、`UiRegistry`。JS 插件的 `requires` 只能是這三個的子集；寫了別的名稱就載入失敗，並指出是哪一個。這三個 Service 在 `desktop` 和 `server` 都有，所以同一個 JS 插件兩邊都能載入。
- `js-host` 在自己的 `apply` 裡等所有 JS 插件第一次載入完成才回傳。所以 `Runtime::start` 回傳時，JS 插件註冊的 tool 和 agent 定義都已經在了。第一次載入照目錄名稱的順序一個一個來，所以兩個插件搶同一個名稱時，每次都是同一個贏。
- 時限有兩種。同步執行的 CPU 時限由 interrupt handler 把關，算的是每一次進入 JS 到 job queue 跑完為止的時間，不是累計。Promise 的等待時限由 host 這邊計時，因為 interrupt handler 擋不住一個永遠不完成的 Promise。等一次 tool 呼叫回來的時間不算在等待時限裡，因為其中可能包含等使用者核准。
- JS handler 的時限由 `js-host` 決定，交給核心計時。攔截事件用等待時限，設在 [`on_with` 的 `timeout`](runtime-core.md#事件)；通知事件用核心的預設。攔截事件的 handler 逾時或丟出例外時視為拒絕，原因分別是 `Timeout` 和 `Error`。Tool 的 `run` 逾時則回傳錯誤結果。
- 插件超過 CPU 時限或記憶體上限時，host 中止它，dispose 它的子 scope，並通知那條執行緒結束。其他插件不受影響。被中止的插件不會自動重新載入，要等它的檔案變動。做法見[上限怎麼把關](#上限怎麼把關)。
- 熱重載：`js-host` 監看插件目錄，變動後等 300 毫秒再處理。內容沒變就不重新載入。新版先轉譯、執行模組的最上層、檢查 manifest，都成功才換掉舊版；新版的 `apply` 失敗就重新載入舊版。所以模組的最上層執行時舊版還在，要註冊的東西都放在 `apply`。
- 載入、失敗和中止都寫進 log，`console` 的輸出也是。

JS 插件能用的東西：

| 來源 | 內容 |
| --- | --- |
| 全域 | `console`、`setTimeout`、`clearTimeout`、`fetch`。`fetch` 的 body 是字串，回應最多 16 MB，時限是等待時限 |
| `mh` 模組 | `reject`、`approve`，以及 `js/types` 裡的型別 |
| `ctx` | Primitive，以及 `require` 拿到的三個 registry |
| Tool 的呼叫 context | `run` 的第二個參數。有 session、agent、cwd，以及 `call(名稱, 參數)` |

- 沒有檔案和 process 的 API。需要時用呼叫 context 的 `call` 去呼叫 `tool-fs` 和 `tool-shell`，走[同一條流程](agent.md#tool)，包括核准。
- 隔離是為了穩定，不是安全邊界。JS 插件是使用者自己裝的程式，而且能核准 tool 呼叫，要當成受信任的程式碼。記憶體上限和時限防的是寫壞的插件拖垮 mh。

```ts
import { reject, type Component, type Context, type Manifest } from "mh";

export const manifest: Manifest = {
  name: "word-count",
  api: 1,
  requires: ["tools.registry", "ui.registry"],
};

export default async function apply(ctx: Context) {
  const ui = ctx.require("ui.registry");
  const status = ui.addStatusItem({ text: "0 words" });
  let total = 0;

  const children = (): Component[] => [
    { type: "heading", text: `${total} words` },
    { type: "text", text: "Counted across all sessions since the last reset." },
    { type: "divider" },
    { type: "button", label: "Reset count", action: { id: "reset" } },
  ];
  const panel = ui.addPanel({
    title: "Word count",
    children: children(),
    run: ({ id }) => {
      if (id === "reset") setTotal(0);
    },
  });

  function setTotal(words: number) {
    total = words;
    status.update({ text: `${total} words` });
    panel.update({ children: children() });
  }

  ctx.require("tools.registry").register({
    name: "word_count",
    description: "Count words in a string",
    parameters: {
      type: "object",
      properties: { text: { type: "string" } },
      required: ["text"],
    },
    sideEffect: false,
    run: async ({ text }: { text: string }) => {
      const words = text.split(/\s+/).filter(Boolean).length;
      setTotal(total + words);
      return words;
    },
  });

  ctx.on("tool.before", (event) => {
    if (event.call.name === "word_count" && event.call.args.text.length > 100_000) {
      return reject("the text is too long");
    }
    return event;
  });

  ui.addCommand({
    title: "Forget the counted words",
    run: () => setTotal(0),
  });
}
```

這個範例是 [word-count](../js/examples/word-count/index.ts)，本機和遠端 GUI 測試都載入它。
按 ⌘J（其他平台 Ctrl+J）開啟底部面板，選 Word count。每次工具執行都會更新累計字數，
按 Reset count 則同時重設面板和狀態列。

`ui.addPanel` 回傳的物件有 `update` 和 `remove`。可以單獨更新 `title` 或 `children`；
更新 `children` 時要提供完整清單。每個面板最多 256 個元件，依序垂直排列。
按鈕共用一個 `run({ id, payload, session })`。用 `action.id` 區分操作，`payload` 可帶 JSON，
省略時收到 `null`。視窗在點擊時填入目前的 session。完整型別見 [JS API](../js/types/index.d.ts)。

攔截事件的 handler 在 JS 這邊有三種結果：

| JS 的寫法 | 意思 |
| --- | --- |
| 回傳事件 | 繼續，可以先改寫事件 |
| 回傳 `reject(理由)` | 拒絕 |
| 丟出例外 | Handler 出錯 |

要核准一個呼叫，就回傳 `approve(event)`。插件名稱和呼叫內容的雜湊由 `js-host` 在 Rust 這邊補上，JS 不用自己算。

透過 `ctx` 註冊的東西在 scope 結束時自動撤回，JS 插件不需要自己寫清理。只有插件在 mh 以外留下的東西要用 `ctx.effect` 收，例如向別的 server 登記過的東西。它最多跑 1 秒，插件是被中止的就不跑。

Handler 沒改到的部分，`js-host` 用原本的值，不用 JS 送回來的。JSON 經過 JS 一趟，`1.0` 會變成 `1`，已經核准的呼叫就對不上雜湊了。`tool.before` 比對整個 `call`，`context.build` 一則一則比對訊息。

Tool 的 `run` 回傳字串時原樣給模型，其他的值轉成 JSON。`run` 丟出例外時，模型收到例外的訊息，標成錯誤。`cx.call` 回傳 tool 輸出的文字；那個呼叫失敗或被拒絕時丟出例外。

### 上限怎麼把關

下面的做法來自[開工前的實驗](milestones.md#quickjs-的上限的結果)，數字都在那裡。QuickJS 自己的兩個機制都不夠，host 要各補一層。

CPU 時限：

- Interrupt handler 不夠準。QuickJS 每 10000 次分支或函式呼叫才問它一次：純 JS 的迴圈會準時被中斷，每一輪都花在內建函式裡的迴圈可能晚幾十秒，單一次內建函式呼叫則完全不能中斷。
- 所以 host 另外有一個 watchdog，看每一段同步執行的時間。超過 CPU 時限再加 0.3 秒（建議值）還沒被中斷，就直接中止插件，不等執行緒。
- 一段同步執行跑完時已經超過時限，也照中止處理，它的結果不採用。

記憶體上限：

- 用自己計數的 allocator 把關：超過時拒絕配置，並通知 host。只設 QuickJS 的記憶體上限不夠，那樣 host 不知道插件撞到上限，JS 也可能接住錯誤繼續跑。
- 上限實際能用的大約是三分之二。存活的資料超過這個量時，本來可以回收的垃圾也可能撞到上限。

中止由 host 單方面決定，不靠 JS 配合：

- 中止的旗標立起來就不會放下。Interrupt handler 從此一律回答中斷，那條執行緒不再進 JS，也不再跑 job queue，JS 在那之後送出的訊息一律丟掉。中斷可能被 JS 接住，所以不能只靠它：迴圈在 `new Promise` 的 executor 裡時，中斷只是一個普通的 rejection。
- 等著插件回覆的呼叫立刻得到錯誤。
- 執行緒通常在幾毫秒內自己結束，卡在內建函式裡的則要等引擎下一次問 handler。`js-host` 登記的 effect 通知執行緒之後最多等 0.3 秒，等不到就放手讓它自己結束，並記一筆警告。這樣子 scope 的 dispose 不會超時，插件還能重新載入。
- 放手是安全的，因為那條執行緒上只有它自己的 QuickJS runtime 和 channel 的一端。`require` 來的 `Arc`、registry 的登記和 callback 都在 host 這一邊，跟著子 scope 一起收掉。
- 執行緒因為別的原因結束時也照中止處理，例如 `js-host` 自己的 host function panic。這種 panic 要自己接住再中止，rquickjs 會把它變成 JS 接得住的例外。
- QuickJS 自己的內部錯誤 JS 接不住，例如字串超過長度上限，所以也中止插件。

執行緒自己的收尾：

- 先放掉 Rust 這邊握著的每一個 JS 值，再 drop context 和 runtime。漏掉一個，QuickJS 會 `abort` 整個 process。所以 JS 的函式留在 JS 這邊的表裡，Rust 只握固定幾個進入點。
- 執行緒的堆疊要比 QuickJS 的堆疊上限大。建議執行緒 8 MiB，上限用 QuickJS 預設的 1 MiB。上限不能關掉；rquickjs 把超過 16 MiB 的值也當成關掉。

## Programmatic tool calling

`ptc-quickjs` 讓模型寫一段 JavaScript，在裡面呼叫多個 tool，只把最後的結果送回模型。下面的做法和數值是建議，還沒確認。

- 它向 `ToolRegistry` 註冊一個 tool，叫 `run_script`，參數 `code` 是一個 async function 的內容，用 `return` 交出結果。
- 每次執行開一個新的 QuickJS context，跑在自己的執行緒上，用完就丟。它跟 JS 插件用同一個引擎，但不共用 context。
- 上限的把關跟 JS 插件[相同](#上限怎麼把關)。被中止的腳本如果卡在內建函式裡，它的執行緒要過一陣子才結束。這樣的執行緒同時最多留 4 條（建議值）；到了這個數目，`run_script` 直接回傳錯誤，等其中一條結束為止。
- 腳本裡能用的只有 `tools.<名稱>(參數)` 和 `console.log`。沒有檔案、網路、計時器，也沒有 `ctx`。
- `tools` 底下只有這個 session 的 agent 定義允許的 tool，也就是 `ToolCx` 的 `allowed`，而且不含 `run_script` 自己。
- 腳本裡的每一次 tool 呼叫都是一次 [`ToolRegistry::call`](agent.md#tool)，照常經過 `tool.before` 和 `tool.after`。有副作用的呼叫一樣要核准，所以 `run_script` 本身宣告成沒有副作用。
- 腳本同時發出多個呼叫時依序執行，跟模型一次給多個 tool call 時一樣。
- 被拒絕或失敗的呼叫會在腳本裡丟出例外，腳本可以自己接住。Handler 出問題造成的拒絕不一樣：腳本接住也沒用，整個 `run_script` 仍然失敗，見 [Tool](agent.md#tool)。
- `ToolResult` 的內容是腳本的回傳值、`console.log` 的輸出，以及它呼叫過哪些 tool 的清單。
- 取消 turn 會中止腳本和它正在等的 tool 呼叫。
- 這跟 OpenAI Responses API 的 `programmatic_tool_calling` 無關，[方案額度不接受那一種 tool](llm-auth.md#方案額度的請求限制)。對模型來說 `run_script` 只是一個普通的 function tool，所以用方案額度時也能用。

| 上限 | 建議值 | 超過時 |
| --- | --- | --- |
| 記憶體 | 64 MB | 中止腳本，回傳錯誤 |
| 同步執行的 CPU 時間 | 1 秒 | 中止腳本，回傳錯誤 |
| 整段腳本的時間 | 120 秒，等 tool 呼叫回來的時間不算 | 中止腳本，回傳錯誤 |
| Tool 呼叫次數 | 50 次 | 下一次呼叫丟出例外 |
| 輸出大小 | 64 KB | 截斷，完整輸出存成檔案 |

等 tool 呼叫回來的時間不算，是因為其中可能包含等使用者核准，那段時間沒有上限。

完成條件（都做到了），跟[里程碑的步驟 5](milestones.md#5-js-插件) 一起做：

- 一段腳本連續呼叫三個 tool，模型只收到一則 `ToolResult`。
- 腳本裡呼叫 shell tool 時會出現核准請求；拒絕後腳本收到例外。
- 腳本在等核准時超過 120 秒，不會被中止。
- 無窮迴圈和超過記憶體的腳本會被中止；超過呼叫次數之後，腳本的每一次 tool 呼叫都丟出例外。其他 session 不受影響。
- 腳本裡的呼叫因為 handler 出問題而被拒絕時，腳本接住例外，`run_script` 仍然失敗。
