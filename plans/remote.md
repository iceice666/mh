# Remote 協定

遠端的主要邊界是 `AgentService`。Client 這邊的 `rpc-client` 插件提供一個代理實作，UI 插件分不出 agent 是在本機還是在另一台機器。

## 兩個插件

| 插件 | 需要 | 提供 | 做什麼 |
| --- | --- | --- | --- |
| `rpc-server` | `export` 列出的 Service，最多是 `AgentService`、`AuthService`、`UiFeed` | — | 開一個 listener，把請求轉給本機的 Service |
| `rpc-client` | — | `AgentService`、`AuthService`、`UiFeed` | 連到 server，把方法呼叫轉成請求 |

Server 只匯出 profile 裡明確列出的 Service。第一版這張清單最多三個：`AgentService`、登入用的 `AuthService`、UI 貢獻用的 `UiFeed`。`rpc-server` 的 `requires` 只包含有匯出的 Service，所以步驟 3 還沒有 `contrib-core` 時，不匯出 `ui` 就能啟動。

## 連線

- Transport：WebSocket。一條連線上同時跑多個請求和多個訂閱。
- 編碼：JSON，方便用手除錯。
- 認證：設定檔裡的 bearer token，放在 WebSocket 升級請求的 `Authorization` header。
- 加密：mh 自己不做 TLS，交給 Tailscale 或 SSH tunnel。
- `rpc-server` 預設只綁 `127.0.0.1`。要綁其他位址，得在設定裡明確寫出來。

## 訊息格式

```json
{"id": 7, "method": "agent.prompt", "params": {}}
{"id": 7, "result": {}}
{"id": 7, "error": {"code": "session_busy", "message": "..."}}
{"sub": 3, "event": {}}
{"sub": 3, "end": "lagged"}
```

- `subscribe` 的回應帶一個訂閱編號 `sub`，之後的事件用它標記。取消訂閱是一個普通的請求。
- 單一 frame 的大小上限建議 1 MB。
- 每個訂閱有一個有界的佇列。Client 太慢讓佇列滿了，server 就結束這個訂閱並標記 `lagged`；client 從最後收到的 `seq` 重新訂閱。
- `UiFeed` 的訂閱沒有 `seq`。每次訂閱先收到完整的快照，再收到變更；重連或 `lagged` 之後重新訂閱，用新的快照取代舊的內容。
- 斷線時 `rpc-client` 不撤回 `AgentService`。進行中的呼叫回傳傳輸錯誤，訂閱暫停；它在內部重連，連上後從最後的 `seq` 接續。UI 插件不會因為斷線被卸載，輸入到一半的文字不會消失。

## 失敗語意

| 情況 | 行為 |
| --- | --- |
| 請求逾時 | 回傳傳輸錯誤。Client 可以用同一個 `RequestKey` 重送 |
| 重複的 `prompt` | Server 用 `RequestKey` 辨認，回傳原本的 `TurnId`，不開新 turn |
| 斷線 | Server 上的 turn 繼續跑。Client 重連後從最後收到的 `seq` 重新訂閱 |
| 斷線時有等待中的核准 | 核准請求留在 log 裡，重連後會再看到 |
| `cancel` 沒送到 | Client 重連後看到 turn 還在跑，由使用者再按一次 |
| `UiFeed::invoke` 逾時或斷線 | 回傳傳輸錯誤，不自動重送，因為 Command 不一定能安全地重複執行。由使用者決定要不要再按一次 |
| 協定版本不符 | 握手階段就拒絕，兩邊都顯示對方的版本 |

## 第一版不跨機器的東西

檔案瀏覽和終端機需要各自的可遠端 contract，第一版沒有。所以 remote client 有對話、session 清單和狀態列，沒有遠端機器的檔案樹和 shell。
