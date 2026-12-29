# LLM provider 與登入

## LLM provider

第一版接四個 provider，但只需要實作三種 API 協定。OpenCode Zen 和 OpenCode Go 是 gateway，裡面每個模型走的都是這三種協定之一。

| 協定 | 插件 | 用到它的 provider |
| --- | --- | --- |
| OpenAI Chat Completions | `llm-openai-chat` | OpenAI、OpenCode Zen、OpenCode Go |
| OpenAI Responses | `llm-openai-responses` | OpenAI、OpenCode Zen、OpenCode Go |
| Anthropic Messages | `llm-anthropic-messages` | Anthropic、OpenCode Zen、OpenCode Go |

- `llm-core` 提供 `Llm`，並管理一份 provider 表。協定插件把自己註冊進 `llm-core`。
- Provider 是設定，不是插件：名稱、base URL、認證方式，以及每個模型走哪種協定。四個 provider 有內建的預設值。
- 模型用 `provider/model` 指定，`llm-core` 依 provider 表選協定。
- `Llm` contract 用 mh 自己的訊息和串流型別，協定插件負責轉換。各協定特有的推理區塊原樣存進 log，下次送回同一個協定時原樣帶上。
- 認證方式有兩種：API key，以及 OpenAI 的 Sign in with ChatGPT。API key 從環境變數或設定目錄裡的檔案讀取。

執行時的規則：

- 切換模型而換了協定時，舊協定的推理區塊不送給新協定。
- 用方案額度時請求帶 `store: false`，所以多輪之間的推理要靠 log 裡存的推理區塊帶回去。
- 遇到 429 和 5xx 會退避重試，建議最多 3 次。之後 turn 以失敗結束。
- API key 的讀取順序：環境變數優先，其次是設定目錄裡的檔案。

## Sign in with ChatGPT

OpenAI 這個 provider 可以用使用者的 ChatGPT 方案額度，走 OpenAI 公開的 Sign in with ChatGPT 流程。Anthropic 和 OpenCode 的兩個 gateway 維持 API key。

- 登入流程和保管憑證分成兩塊：
  - `crates/siwc` 是函式庫，負責開瀏覽器、loopback callback、PKCE 和驗證 token，回傳一份 `CredentialRecord`。
  - `auth-siwc` 插件負責保存和 refresh 憑證，提供 `AuthService`，並把憑證交給 `llm-core`。
- 流程照 [OpenAI 的文件](https://developers.openai.com/siwc/token-sharing-open-source)：開瀏覽器登入，用 loopback callback 和 PKCE。第一次登入會拿到一個 `client_id`，之後重複使用。
- 每台機器有一個固定的 host id，在第一次登入前產生並存檔。mh 用 `urn:uuid:` 格式的 UUIDv4。
- 用這個憑證送出的請求只走 Responses 協定，並帶 `store: false` 和 `stream: true`。所以用方案額度的模型只會經過 `llm-openai-responses`。
- 憑證和 host id 存在資料目錄，檔案權限只開給使用者自己，不用系統的 keychain。
- 登入的入口有兩個：命令列的 `mh auth login openai`，以及 GUI 裡的一個 Command。
- GUI 的 Command 由 `ui-auth` 插件註冊。它需要 `UiShell` 和 `AuthService`：先呼叫 `siwc` 完成登入，再呼叫 `AuthService::import`。`desktop` 和 `remote` 用同一段程式，差別只在 `AuthService` 是本機的還是 `rpc-client` 的代理。
- OpenAI 的文件只涵蓋開源、在使用者自己機器上跑的 app。付費或遠端代管的 app 要另外向 OpenAI 申請，所以 mh 要維持開源才能用這個流程。
- `server` profile 跑在沒有瀏覽器的機器上。OpenAI 的做法是先準備好 host id，再把憑證安全地搬過去。mh 的做法見[在 server 上登入](#在-server-上登入)。

照 OpenAI 的 [Registration and sign-in](https://developers.openai.com/siwc/token-sharing-open-source/sign-in) 文件，`siwc` 和 `auth-siwc` 實作時要做到：

- `redirect_uri` 是 `http://127.0.0.1:<port>/auth/callback`。不能換成 `localhost`，只有 port 可以變。同一次登入裡，授權請求和換 token 要用完全相同的 URI。
- 第一次註冊用 `client_id=dynamic_agent_client` 並帶 `agent_name_hint`。之後改用拿到的 `client_id`，不再帶 `agent_name_hint`。
- 每次登入都用新的 `state`、`nonce` 和 PKCE verifier。
- 用 OpenAI 公布的 JWKS 驗 ID token 的簽章，再檢查 issuer、audience、到期時間和 `nonce`。
- 檢查 token 回應裡核發的 scope 包含 `chatgpt.tokens.use.direct`，之後才送推理請求。
- Refresh 之後，access token、到期時間、scope 和新的 refresh token 一起原子性寫入，檔案權限是 `0600`。
- 帳號用「核發的 `client_id` 加驗證過的 `sub`」識別，每一組一份記錄。第一版一次只用一個帳號，但儲存格式照這個鍵，之後加多帳號不用搬資料。

## 在 server 上登入

OpenAI 的 [Self-hosted VMs](https://developers.openai.com/siwc/token-sharing-open-source/self-hosted-vms) 文件要求在使用者自己的電腦上完成 OAuth，再把憑證搬到主機上。mh 照這個流程做：由本機的 mh 完成登入，再把憑證交給 server。

一份憑證只有一台機器持有。Refresh token 每次 refresh 都會換新，兩台機器各自 refresh 同一份憑證，可能讓其中一台的 token 失效，所以交給 server 的憑證一律重新登入取得，不搬 `desktop` 正在用的那份。

1. Server 第一次啟動時產生並保存自己的 host id。
2. 使用者在本機用 mh 完成一次新的登入。這一步跟 `desktop` profile 的登入是同一段程式，用的是本機的 host id。
3. 本機的 mh 把這份憑證記錄交給 server，本機不保存其中的 token，只保存 host id 和 `client_id`。Server 匯入時保留自己的 host id。
4. 之後的 refresh 都由 server 自己做。

第 3 步有兩個入口：

| 入口 | 做法 |
| --- | --- |
| 命令列 | 在本機執行 `mh auth push`，登入後透過已認證的遠端連線把憑證送給 server。也可以用 `mh auth export` 登入並產生檔案（權限 `0600`），自己用 SSH 複製過去，再在 server 上執行 `mh auth import`。 |
| Remote client | `ui-auth` 的登入 Command 在本機完成登入後，自動呼叫 `AuthService::import`。 |

```rust
#[async_trait]
pub trait AuthService: Send + Sync {
    /// 匯入一份在別台機器上完成登入的憑證。Server 保留自己的 host id。
    async fn import(&self, record: CredentialRecord) -> Result<AccountInfo>;
    async fn status(&self, provider: ProviderId) -> Result<Option<AccountInfo>>;
    async fn logout(&self, provider: ProviderId) -> Result<()>;
}
```

- `AuthService` 是可遠端的 contract，`rpc-server` 的匯出清單要加上它。
- `import` 可以安全地重送。`auth-siwc` 記住每份匯入記錄的 refresh token 的雜湊；收到同一份就回傳成功，不蓋掉已經 refresh 過的 token。同一個帳號的新記錄則取代舊的。
- `import` 失敗時，本機把記錄留在記憶體裡讓使用者重試，不寫進檔案。Process 結束後就要重新登入。
- 憑證記錄裡有 refresh token。`rpc-server` 預設只接受來自 loopback 的 `import`，例如經過 SSH tunnel 的連線。要在 Tailscale 這類已加密的網路上直接用，得在設定裡明確打開。
- OpenAI 的文件說，搬過去的 session 目前沒有分主機的用量統計，也不能單獨撤銷。
- OpenAI 的文件沒有說明兩件事，實作時要實測：在本機替 server 登入時該用哪一台的 host id，以及同一個 `client_id` 的多份 session 是否互不影響。
- mh 不支援讓 server 自己換 token 的做法，包括把 callback URL 貼回 server，以及由 remote client 轉交 callback。
