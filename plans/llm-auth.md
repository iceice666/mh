# LLM provider 與登入

標著步驟 6、8 的內容是 [2026-12-30 重新設計 GUI](decisions.md#2026-12-30-重新設計-gui-之後)之後的規格，還沒實作。

## LLM provider

第一版接四個 provider，實作三種 API 協定。OpenCode Zen 和 OpenCode Go 是 gateway，同一個協定的端點後面可能是不同廠商的模型。

| 協定 | 插件 | 用到它的 provider |
| --- | --- | --- |
| OpenAI Chat Completions | `llm-openai-chat` | OpenAI、OpenCode Zen |
| OpenAI Responses | `llm-openai-responses` | OpenAI、OpenCode Zen |
| Anthropic Messages | `llm-anthropic-messages` | Anthropic、OpenCode Zen |

- `llm-core` 提供 `Llm` 和 `LlmProtocols`，並管理一份 provider 表。協定插件用 `LlmProtocols` 把自己註冊進去，照 [registry 的形狀](contracts.md#registry)。
- Provider 是設定，不是插件：名稱、base URL、認證方式、額外的 header，以及每個模型走哪種協定。四個 provider 有內建的預設值。
- Base URL 是每種協定一個。Zen 的 OpenAI 兩種協定和 Anthropic 的協定就在不同的路徑底下，見[模型清單](milestones.md#gateway-的模型清單)。
- 模型用 `provider/model` 指定，`llm-core` 依 provider 表選協定。
- `Llm` contract 用 mh 自己的訊息和串流型別，協定插件負責轉換。
- 各協定特有的推理區塊原樣存進 log，並記下產生它的 provider、模型和認證方式。
- 認證方式有兩種：API key，以及 OpenAI 的 Sign in with ChatGPT。API key 從環境變數或設定目錄裡的檔案讀取。
- `llm-core` 把這次請求用的認證方式交給協定插件。用方案額度時，`llm-openai-responses` 照[方案額度的請求限制](#方案額度的請求限制)調整請求。

兩個 gateway 要注意的地方：

- OpenCode 的文件現在把 Zen 叫做 Console models，舊的網址會轉過去。這份 spec 沿用 Zen 這個名稱。
- Zen 上 Gemini 的原生協定是 Google 的格式，mh 沒有實作。[Zen 的文件](https://opencode.ai/docs/console/models/)說每個文字模型也能透過其他協定呼叫，由 gateway 轉換。第一版靠這個讓 Gemini 走 `llm-openai-chat`。模型清單上 Gemini 只列了 Google 的兩種協定，但在 Go 上[實測](milestones.md#responses-的真實串流的結果)是通的，包括 tool call；Zen 沒有測。
- OpenCode Go 不在上面的表裡，它三種協定的模型都有。[Go 的文件](https://opencode.ai/docs/console/go/)說它的文字模型一樣能透過其他協定呼叫。
- 兩個 gateway 的模型清單不用 key 就拿得到：`GET https://opencode.ai/zen/v1/models` 和 `GET https://opencode.ai/inference/go/v1/models`。每個模型列出它支援的協定、各協定的 base URL、context 的上限和價格。`llm-core` 從這份清單建立這兩個 provider 的模型表，不內建。
- 清單裡的 base URL 只有在使用者沒有自己設，而且跟內建的同一個 origin 時才用。Key 會送到那個網址，所以清單不能把它指到別的主機。反過來，provider 的額外 header 也只有在清單跟某個 base URL 同一個 origin 時才送給清單的網址。
- 每個請求都帶 `x-opencode-session`，同一個 session 用同一個值。Go 少了它就回 400。Go 的文件另外要求 client 用自己的 user agent。
- 有 Go 訂閱的 key 不能用 Zen 的 URL 呼叫 Go 已經包含的模型，會回 403。這時把錯誤訊息原樣給使用者看，不自動換 provider。
- Responses 的 tool 一律帶 `strict: false`。這個協定省略 `strict` 時當成 `true`，而 strict 模式不接受可以省略的參數。
- 經過轉換的模型不一定接受 `strict: true`，例如 Gemini。Tool 只在模型清單的 `api.*.capabilities.tools.strict` 是 `true` 時才帶它。

執行時的規則：

- 推理區塊只有在 provider、模型和認證方式都跟產生它的那次相同時，才原樣送回去；有一項不同就不送。送錯的後果各家不同：Go 默默丟掉，方案額度可能整個請求回 400 `invalid_encrypted_content`。只看協定不夠，因為同一個協定的端點可能服務不同廠商的模型，例如 Zen 的 Responses 端點同時有 GPT 和 Grok。
- 例外是 Claude。在同一個 provider 上從一個 Claude 模型換到另一個時，推理區塊全部照送，讀不懂的由 API 自己丟掉。照上一條規則會變成只拿掉中間幾個，那會讓後面的推理失效。這一條的依據是 Anthropic 的文件，還沒實測。
- `llm-anthropic-messages` 送回去的內容跟收到的一樣：文字是空的 `thinking` block 也要留著，順序不變。收到「推理屬於另一段對話」的 400 時，加上 `block_binding` 的 `drop_block` 重送一次，這個 session 之後的請求也都帶著它。平常不帶，因為那會蓋掉自己的錯誤。
- `llm-openai-chat` 把 `reasoning_content`、`reasoning` 和 `reasoning_details` 照收到的欄位存下來，也照原本的欄位送回去。同一個模型可能今天用這個、明天用那個，所以不照模型決定欄位。
- Tool call 的 id 原樣送回去，不換成 mh 自己的。有的上游用它找回推理。
- 用方案額度時請求帶 `store: false`，所以多輪之間的推理要靠 log 裡存的推理區塊帶回去。`store: false` 時預設就會附上，不用 `include`。方案額度也[實測](milestones.md#siwc-的結果)過。
- 遇到 429 和 5xx 會退避重試，建議最多 3 次。之後 turn 以失敗結束。重試時 `AssistantDelta` 的嘗試次數加一，見 [Session 事件](agent.md#session-事件)。
- `retry-after` 超過一個上限時不重試，turn 直接以失敗結束。Zen 的免費額度用完時回的 `retry-after` 超過一小時。

HTTP 這一層的規則，依據是[實驗](milestones.md#http-和-sse-的結果)：

- 協定插件用 reqwest 和它預設的 rustls，SSE 用 eventsource-stream。
- 不跟隨轉址：對話內容和自訂的 header 會跟著送到另一台主機。
- 不設整個請求的時限，那會切斷還在進行的串流。設連線的時限（建議 10 秒），以及兩次讀取之間的時限（建議 120 秒）。後者量的是位元組，不是事件：gateway 在模型沉默時送 SSE 註解，[實測](milestones.md#chat-completions-和-messages-的真實串流的結果)有一條串流 99 秒沒有事件，但是正常的。
- 取消一次模型呼叫就是丟掉 response，不用另外通知 server。
- HTTP 200 不代表請求被接受。在 Responses 上，context 超過上限和少了 tool 結果都是 200，之後才在串流裡送 `error` 事件；另外兩種協定回 400。協定插件要把它當成跟非 2xx 一樣的錯誤，用 `code` 分辨種類。
- 不檢查成功回應的 `content-type`，方案額度的串流沒有這個 header。不認識的事件種類跳過。
- 要不要重試看 status 和 `code`，不看錯誤的 `type`。
- 串流中的 item 分開累積，因為兩個 item 可能交錯。Responses 用 `output_index`，Messages 和 Chat Completions 的 tool call 用 `index`。
- `Usage` 的 input 一律包含從 cache 讀的部分。Messages 的 `input_tokens` 不包含，插件要自己加上去。
- 送回歷史時保留 `message` 的 `phase`。每個 `function_call` 都要有對應的結果，不然整個請求被拒絕。
- 收到協定的結束事件才算成功。Body 正常結束但少了結束事件時 reqwest 不會回報錯誤，協定插件要自己把它當成失敗。
- 非 2xx 的回應要自己看 status，reqwest 不把它當成錯誤。錯誤的 body 各家形狀不同，也可能不是 JSON：找得到 `error.message` 就用，找不到就用整段文字。
- 分辨失敗的種類時，逾時看 reqwest 的 `is_timeout()`，連不上看 `is_connect()`。連線中途斷掉落在 `is_decode()`，不是 `is_body()`。
- 用量上限不重試。方案額度回傳 429 `subscription_sharing_usage_limit_exceeded` 時，turn 直接以失敗結束，訊息請使用者到 ChatGPT 設定的 Usage 頁查看。
- API key 依序從環境變數、設定目錄的 [`.env`](profiles.md#api-金鑰) 和 `keys/<provider>` 讀取。每次請求都重讀，所以換 key 不用重啟。
- `Usage` 的 `cost` 從步驟 6 起用模型清單的價格算，見[花費](#花費)。
- 方案額度只有 provider `openai` 能設。`llm-core` 啟動時拒絕其他 provider，以及設成其他協定的模型。
- Messages 的 `max_tokens` 是必填。用模型清單的 `limit.output`，最多 64000；清單沒有時用 32000。
- Messages 的請求在最上層帶 `cache_control`，由 API 決定標在哪裡。Go 上的 Claude、Qwen 和 MiniMax 都接受，第二次請求就讀到 cache。
- Key 放在哪個 header：`api.anthropic.com` 用 `x-api-key`，其他主機一律用 `Authorization: Bearer`。

## 原生網頁搜尋

在 [profile](profiles.md#網頁搜尋) 的 `[plugin.llm-core.provider.<名稱>]` 設定 `native_web_search`。開關只作用於該 provider。每次請求依目前模型的協定決定是否提供搜尋，切換模型時不沿用上一個 provider 的設定。

- [OpenAI Responses](https://developers.openai.com/api/docs/guides/tools-web-search) 在頂層 `tools` 加上 `{"type":"web_search"}`。用 [Sign in with ChatGPT](https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations) 時，本機函式仍放在 `additional_tools`。Chat Completions 不加原生工具。
- [Anthropic Messages](https://platform.claude.com/docs/en/agents-and-tools/tool-use/web-search-tool) 使用 `web_search_20250305`。收到 `pause_turn` 時把完整的 assistant 內容送回去，最多續傳五次。原始搜尋結果與引用存成只有原協定會解讀的區塊，跟推理資料用同一套來源檢查。其他 provider 只看到帶來源連結的文字。
- 兩個協定都把來源轉成 Markdown 連結。搜尋由 provider 執行，agent 不會再執行一次。若 provider 拒絕請求，mh 會顯示錯誤，不會自動把查詢轉交 Brave。mh 的 token 費用估算未包含搜尋費。
- Agent 的工具篩選必須允許 `web_search`。只讀專案檔案的 `explore`、產生標題和壓縮對話的請求都不開原生搜尋。

## 推理的強度和顯示

步驟 6。

- `LlmRequest` 多一個 `effort`。三個協定插件各自轉成自己的參數；沒有指定時不帶，由 provider 用它的預設值。
- 可以選的等級從模型清單的 `capabilities.reasoning.effort` 來，是一串字串，例如 `none`、`low`、`medium`、`high`、`xhigh`、`max`。2026-12-30 的 Go 清單有 42 個模型，其中 28 個有這一項。沒有這一項的模型不能調，請求不帶強度，UI 也不顯示。
- 直接連 OpenAI 和 Anthropic 時沒有清單可讀。Provider 的設定可以替模型寫等級；沒寫就不能調。
- 清單另外有 `capabilities.effort_updates`。它是 `false` 的四個模型在對話中途改強度，[實測](milestones.md#推理的強度和摘要的結果)都成功，所以 mh 不看這個欄位，`set_model` 隨時可以改強度。
- 推理區塊多一份看得懂的摘要：`Block::Reasoning` 多一個 `summary`，協定插件把 provider 給的推理文字放在這裡，沒有就是空的。原本的 `data` 照樣原封不動，只有產生它的協定讀得懂。UI 只顯示 `summary`。
- 串流時，`LlmEvent` 多一個 `Reasoning`，`agent-default` 把它轉成 live 事件 [`ReasoningDelta`](agent.md#session-事件)。重試時跟文字一樣丟掉重來。
- 訂閱的快照不帶推理的摘要。重連之後，進行中那一段從空的開始；回覆完成時 `AssistantMessage` 裡有整份。
- 三種協定的參數和事件[實測](milestones.md#推理的強度和摘要的結果)過了，都經過 OpenCode Go：

  | 協定 | 強度 | 要摘要 | 摘要的事件 |
  | --- | --- | --- | --- |
  | Responses | `reasoning.effort` | `reasoning.summary` 設成 `auto` | `response.reasoning_summary_text.delta` |
  | Messages | `output_config.effort` | `thinking.display` 設成 `summarized` | `thinking` block 的 `thinking_delta` |
  | Chat Completions | `reasoning_effort` | 不用 | `delta.reasoning_content`，有的模型是 `delta.reasoning` |

- 摘要不是選項：模型清單說這個模型會推理時就要求。不要求時 Claude 的推理文字是空的，UI 就只剩時間。
- 清單沒說會推理的模型不帶這些欄位。不推理的模型可能拒絕 `reasoning` 或 `thinking`，而設定裡手寫的模型和方案額度的模型，清單什麼都沒說。手寫的模型列了 `efforts` 就算會推理。
- 清單沒有列的等級，有的模型回 400，有的默默收下，還有的因此不推理了。所以 `llm-core` 自己照清單檢查：模型沒有列這個等級時請求不帶強度，`set_model` 則回傳 `InvalidEffort`。
- 一則回覆可以完全沒有推理，即使模型能推理、也帶了強度。這是正常的情況。
- 方案額度收不收 `xhigh` 和 `max`，以及它的模型清單有沒有列等級，還沒測。它的清單現在不給等級，所以用方案額度的模型不能調。

## 花費

步驟 6。

- 價格從模型清單的 `cost.text` 來：input、output、讀 cache 和寫 cache 各一個價格，另外有依 context 的長度加價的 `overrides`。
- 單位是每百萬 token 的美元。清單本身沒有寫，OpenCode Go 的文件寫了：「Token prices are per 1M tokens」。
- 寫 cache 的價格可能是一個數字，也可能每種保存時間各一個。mh 的請求不指定保存時間，所以用最便宜的那一個。
- 清單還有 `multipliers`：一週裡的某些時段整筆加倍，條件用 `utc_days`、`utc_hours`、`all` 和 `any` 寫。`llm-core` 照呼叫結束的時間算。遇到看不懂的條件時這次呼叫的 `cost` 是 `None`，不給一個可能錯的數字。
- `Usage` 的 `input` 包含讀 cache 和寫 cache 的 token，所以先扣掉它們，剩下的才用 input 的價格。清單沒有 cache 的價格時，那些 token 照 input 算。
- `llm-core` 在每次模型呼叫結束時算出 `Usage` 的 `cost`。
- 沒有價格的模型還是 `None`：直接連 OpenAI 和 Anthropic 的，以及用方案額度的。Provider 的設定可以替模型寫價格：`price = { input = 3.0, output = 15.0, cache_read = 0.3, cache_write = 3.75 }`，後兩個可以不寫。
- Turn 的金額是各次呼叫的和。其中一次算不出來，整個 turn 就是 `None`，UI 不顯示一個偏低的數字。

## 圖片

步驟 8。`Message::User` 多了 `images`，三個協定插件各自轉成自己的格式。模型收哪幾種圖片看 gateway 的 `modalities.input` 或 Codex 的 `input_modalities`；自己在 profile 裡寫的模型用 `images = ["image/png", …]`。規則在 [agent.md](agent.md#圖片)。

各協定的送法是[實驗](milestones.md#圖片輸入的結果)試出來的，都是 base64：

- Chat Completions：`content` 變成陣列，文字是 `{"type": "text"}`，圖片是 `{"type": "image_url", "image_url": {"url": "data:…;base64,…"}}`。
- Messages：圖片是 `{"type": "image", "source": {"type": "base64", "media_type": …, "data": …}}`，放在文字前面。空的文字不送，會被拒絕。
- Responses：文字是 `input_text`，圖片是 `{"type": "input_image", "image_url": "data:…;base64,…"}`。

沒有圖片的訊息還是原本的樣子，`content` 是一個字串。

## Sign in with ChatGPT

OpenAI 這個 provider 可以用使用者的 ChatGPT 方案額度，走 OpenAI 公開的 Sign in with ChatGPT 流程。Anthropic 和 OpenCode 的兩個 gateway 維持 API key。

- 登入流程和保管憑證分成兩塊：
  - `crates/siwc` 是函式庫，負責開瀏覽器、loopback callback、PKCE 和驗證 token，回傳一份 `CredentialRecord`。它也負責讀寫 host id 和核發的 `client_id`。
  - `auth-siwc` 插件負責保存和 refresh 憑證，提供 `AuthService` 和 `Credentials`。`llm-core` 透過 `Credentials` 拿 access token。
- 流程照 [OpenAI 的文件](https://developers.openai.com/siwc/token-sharing-open-source)：開瀏覽器登入，用 loopback callback 和 PKCE。第一次登入會拿到一個 `client_id`，之後重複使用。
- 每台會存放憑證的機器有一個固定的 host id，第一次需要時產生並存檔。mh 用 `urn:uuid:` 格式的 UUIDv4。OpenAI 建議用 JWK thumbprint，UUID 仍然支援；mh 沒有其他用到金鑰的地方，所以用 UUID。
- Host id 只出現在授權請求裡，參數是 `ext_agent_host_id`。換 token、refresh 和推理請求都不帶它。
- 登入時送出的是憑證最後存放的那台機器的 host id，用 `AuthService::host_id` 取得。在 `desktop` 是本機的；替 server 登入時是 server 的。
- 用這個憑證的推理請求只走 Responses 協定，所以用方案額度的模型只會經過 `llm-openai-responses`。
- 憑證、host id 和 `client_id` 存在資料目錄，檔案權限只開給使用者自己，不用系統的 keychain。
- 登入的入口有兩個：命令列的 `mh auth login openai`，以及 GUI 裡的一個 Command。命令列這邊由 `cli-auth` 插件處理，見[命令列](profiles.md#命令列)。
- GUI 的 Command 由 `ui-auth` 插件註冊。它需要 `UiShell` 和 `AuthService`：先用 `AuthService::host_id` 問到 host id，呼叫 `siwc` 完成登入，再呼叫 `AuthService::import`。`desktop` 和 `remote` 用同一段程式，差別只在 `AuthService` 是本機的還是 `rpc-client` 的代理。
- GUI 的登入按鈕和 Command 的標題用 OpenAI 規定的「Continue with ChatGPT」。
- OpenAI 的文件只涵蓋開源、在使用者自己機器上跑的 app。付費或遠端代管的 app 要另外向 OpenAI 申請，所以 mh 要維持開源才能用這個流程。
- `server` profile 跑在沒有瀏覽器的機器上。OpenAI 的做法是先準備好 host id，再把憑證安全地搬過去。mh 的做法見[在 server 上登入](#在-server-上登入)。

照 OpenAI 的 [Registration and sign-in](https://developers.openai.com/siwc/token-sharing-open-source/sign-in) 和 [Profiles and sessions](https://developers.openai.com/siwc/token-sharing-open-source/profiles-and-sessions) 文件，`siwc` 和 `auth-siwc` 實作時要做到：

- `redirect_uri` 是 `http://127.0.0.1:<port>/auth/callback`。不能換成 `localhost`，只有 port 可以變。同一次登入裡，授權請求和換 token 要用完全相同的 URI。
- 第一次註冊用 `client_id=dynamic_agent_client` 並帶 `agent_name_hint`。之後改用拿到的 `client_id`，不再帶 `agent_name_hint`。
- `agent_name_hint` 固定是 `mh`，每次安裝都一樣。`dynamic_agent_client` 不能存成核發的 id。
- Callback 帶回來的 client id 跟送出的不同時，拒絕這次結果。沿用 `client_id` 登入時 callback 可以沒有它。
- Callback 有 `iss` 時，檢查它是 `https://auth.openai.com`。
- 每次登入都用新的 `state`、`nonce` 和 PKCE verifier。
- 用 OpenAI 公布的 JWKS 驗 ID token 的簽章，再檢查 issuer、audience、到期時間和 `nonce`。
- 檢查 token 回應裡核發的 scope 包含 `chatgpt.tokens.use.direct`，之後才送推理請求。
- Access token 的效期是一小時，快到期時 refresh。Refresh token 的效期是 30 天，每次 refresh 換一個新的，所以 server 閒置超過 30 天就要重新推一次憑證。
- Refresh 之後，access token、到期時間、scope 和新的 refresh token 一起原子性寫入，檔案權限是 `0600`。
- 同一份憑證的 refresh 一次只做一個。`auth-siwc` 在 process 內用一把鎖，process 之間靠[資料目錄的鎖](profiles.md#檔案位置)。兩邊同時 refresh 會讓其中一個 token 作廢。
- Refresh 在自己的 task 裡做完，呼叫它的 turn 被取消也一樣。Server 回應之後舊的 refresh token 就作廢，新的沒存到就等於登出。
- 提早 refresh 因為網路或 5xx 失敗，而舊的 access token 還有一分鐘以上時，繼續用舊的。
- Callback 的 `state` 不對時回 404 並繼續等，不結束登入，因為本機的任何程式都能送東西到那個 port。
- Refresh 回傳 `invalid_grant`、`refresh_token_reused` 這類表示 token 不能再用的錯誤，或推理請求回傳 401 `token_revoked` 時，清掉這份 token，讓 `AuthService::status` 回報需要重新登入，不重試。
- 帳號用「核發的 `client_id` 加驗證過的 `sub`」識別，每一組一份記錄，不同組的記錄互不覆蓋。每個 provider 另外記一個使用中的鍵，`llm-core` 只用這一筆。第一版一次只用一個帳號，但儲存格式照這個鍵，之後加多帳號不用搬資料。
- Token 和授權用的 URL 不寫進 log。
- 換 token 和 refresh 都要帶 `resource=https://api.openai.com/v1`。Token 回應裡有 `earliest_refresh_at`，正常情況照它排 refresh 的時間；實測時提早 refresh 也會成功。
- 方案額度的請求在進到 Responses 之前被拒絕時，body 是 `{"detail": "..."}`，沒有 `error` 物件。其餘的錯誤碼照 [Errors and recovery](https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery)：`subscription_sharing_usage_unavailable` 和 `subscription_sharing_user_unavailable` 可以退避重試，其他的不重試。

### 方案額度的請求限制

照 OpenAI 的 [Models and inference](https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference) 和 [Preview limitations](https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations)。這個流程還在 preview，實作時以這兩頁當時的內容為準。

- 推理請求送到 `POST https://api.openai.com/v1/responses`，access token 放在 `Authorization: Bearer`。不能打 ChatGPT 的 `backend-api`。
- 每個請求帶 `store: false` 和 `stream: true`。收到 `response.completed` 才算成功。
- System prompt 放在 `instructions` 或 developer 訊息裡。`role` 是 `system` 的 message item 會被拒絕。
- 不帶 `previous_response_id`，歷史一律放在 `input`。
- 這些欄位要省略：`background`、`conversation`、`max_output_tokens`、`max_tool_calls`、`metadata`、`moderation`、`multi_agent`、`prompt`、`prompt_cache_retention`、`safety_identifier`、`temperature`、`top_logprobs`、`top_p`、`truncation`、`user`。
- Function tool 要放進 namespace，或用 `additional_tools` 這種 input item 送。
- OpenAI 代管的 tool 大多不能用：image generation、file search、Code Interpreter、computer use、hosted MCP 和 `tool_search`。
- 最上層的 `tools` 不接受 `programmatic_tool_calling`。mh 的 [`run_script`](plugins.md#programmatic-tool-calling) 是普通的 function tool，不受影響。
- 模型清單用 `GET https://api.openai.com/v1/models` 取得，回傳的是這個 ChatGPT 帳號能用的模型。清單在 `models` 裡，名稱是 `slug`，context 上限是 `context_window`，只列 `visibility` 是 `list` 的。方案額度不用 provider 表裡內建的模型清單。

## 在 server 上登入

OpenAI 的 [Self-hosted VMs](https://developers.openai.com/siwc/token-sharing-open-source/self-hosted-vms) 文件要求在使用者自己的電腦上完成 OAuth，再把憑證搬到主機上。mh 照這個流程做：由本機的 mh 完成登入，再把憑證交給 server。

一份憑證只有一台機器持有。Refresh token 每次 refresh 都會換新，兩台機器各自 refresh 同一份憑證，可能讓其中一台的 token 失效，所以交給 server 的憑證一律重新登入取得，不搬 `desktop` 正在用的那份。

1. Server 第一次啟動時產生並保存自己的 host id。
2. 本機的 mh 用 `AuthService::host_id` 問到 server 的 host id，再用它完成一次新的登入。這一步跟 `desktop` profile 的登入是同一段程式，差別只在 host id 是哪一台的。
3. 本機的 mh 把這份憑證記錄交給 server，本機不保存其中的 token，只保存 `client_id`。Server 匯入時檢查記錄裡的 host id 是自己的，不是就拒絕。
4. 之後的 refresh 都由 server 自己做。

第 3 步有兩個入口：

| 入口 | 做法 |
| --- | --- |
| 命令列 | 在本機執行 `mh auth push`，登入後透過已認證的遠端連線把憑證送給 server。也可以不經過連線：先在 server 上用 `mh auth host-id` 印出 host id，在本機用 `mh auth export --host-id <id>` 登入並產生檔案（權限 `0600`），自己用 SSH 複製過去，再在 server 上執行 `mh auth import <file>`。 |
| Remote client | `ui-auth` 的登入 Command 在本機完成登入後，自動呼叫 `AuthService::import`。 |

```rust
#[async_trait]
pub trait AuthService: Send + Sync {
    /// 這台機器的 host id。替它登入時要送出這個 id。
    async fn host_id(&self) -> Result<HostId>;
    /// 匯入一份替這台機器登入取得的憑證。記錄裡的 host id 不是自己的就拒絕。
    async fn import(&self, record: CredentialRecord) -> Result<AccountInfo>;
    async fn status(&self, provider: ProviderId) -> Result<Option<AccountInfo>>;
    /// 先向 OpenAI 撤銷這份 session，再刪掉本機的 token。
    async fn logout(&self, provider: ProviderId) -> Result<()>;
}

/// Local。給 llm-core 用。
#[async_trait]
pub trait Credentials: Send + Sync {
    /// 回傳還沒過期的 access token；快過期時先 refresh。
    async fn access_token(&self, provider: ProviderId) -> Result<Secret>;
    /// Provider 說這個 token 已經撤銷。已經有更新的 token 時什麼都不做。
    async fn revoked(&self, provider: ProviderId, token: &Secret);
}
```

- `AuthService` 是可遠端的 contract，`rpc-server` 的匯出清單要加上它。`Credentials` 是 local 的，access token 不會經過遠端連線；經過連線的只有 `import` 送的那一份憑證記錄。
- `llm-core` 只有在某個 provider 的認證方式是 `siwc` 時才 require `Credentials`。只用 API key 的 profile 不用載入 `auth-siwc`；這時也要拿掉 `ui-auth`，並把 `auth.service` 從 `export` 移除，不然它們會停在 Pending。
- `import` 可以安全地重送。`auth-siwc` 記住每份匯入記錄的 refresh token 的雜湊；收到同一份就回傳成功，不蓋掉已經 refresh 過的 token。
- 同一個鍵（`client_id` 加 `sub`）的新記錄取代舊的，並成為使用中的那一筆。`CredentialRecord` 帶著登入時間，比現有記錄早的匯入會被拒絕，所以一份舊的匯出檔不會蓋掉新的登入。
- `import` 失敗時，本機把記錄留在記憶體裡讓使用者重試，不寫進檔案。Process 結束後就要重新登入。
- `logout` 用 OpenAI 的 `revocation_endpoint` 撤銷 refresh token，再刪掉 access、refresh 和 ID token，保留 `client_id` 和 host id。撤銷沒有得到確認時仍然刪掉本機的 token，並告訴使用者遠端的撤銷沒有確認。
- 憑證記錄裡有 refresh token。`rpc-server` 預設只接受來自 loopback 的 `import`，例如經過 SSH tunnel 的連線。要在 Tailscale 這類已加密的網路上直接用，得在設定裡明確打開。
- Server 執行中時，在同一台機器上執行 `mh auth import` 會因為拿不到[資料目錄的鎖](profiles.md#檔案位置)而失敗。這時改從本機執行 `mh auth push`，或先停掉 server 再匯入。
- OpenAI 的文件說，搬過去的 session 目前沒有分主機的用量統計，也不能單獨撤銷。
- mh 不支援讓 server 自己換 token 的做法，包括把 callback URL 貼回 server，以及由 remote client 轉交 callback。

OpenAI 的文件沒有明說替另一台機器登入時該送哪一台的 host id。mh 送 server 的，理由有兩個：host id 只出現在授權請求裡，而且文件要求每台 host 的 id 各不相同。如果送本機的，同一台筆電替自己和替 server 各登入一次，兩次的 `client_id` 和 host id 都一樣，後一次可能頂掉前一次。

## 要實測的事

OpenAI 的文件沒有回答下面三件事。2026-12-30 [實測](milestones.md#siwc-的結果)都成立，所以 `AuthService` 的形狀不用改：

- 在本機用 server 的 host id 登入，server 匯入後能正常 refresh 和送請求。
- 同一個 `client_id` 底下，不同 host 的 session 互不影響。
- 方案額度的請求會不會附上加密的推理內容，讓推理帶到下一輪。

把憑證真的搬到另一台機器也[測過了](milestones.md#3-remote)，還沒測的是在那裡 refresh。

如果之後發現第一項不成立，就改送本機的 host id，`AuthService::host_id` 就用不到。這時要另外確認：同一台機器替自己和替 server 各登入一次，兩份憑證不會互相頂掉。
