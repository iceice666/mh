# 視窗的 mockup

[ui.md](../ui.md#視窗的版面) 用的四張 mockup。每張是一個不依賴其他檔案的 HTML，用瀏覽器就能打開，旁邊是它的截圖。

| 檔案 | 視窗的大小 | 畫的是什麼 |
| --- | --- | --- |
| [main.html](main.html) | 1440 × 940 | 主視窗：一個正在等核准的 session，右邊開著 Review |
| [new-session.html](new-session.html) | 1440 × 900 | 新的 session：選機器、目錄、分支和 worktree |
| [transcript-states.html](transcript-states.html) | 1440 × 1040 | 對話裡的各種列 |
| [settings.html](settings.html) | 1440 × 900 | 設定的 Models and accounts 那一頁 |

- 外觀照 GPUI Kit 預設的淺色主題畫。介面的文字用英文，跟現在的視窗一樣。
- 上面的文字和數字只是示意。跟 spec 不一樣的地方以 spec 為準。
- 真的視窗可以畫成同樣內容的圖片來比對：`cargo run -p mh-cli --example screens -- target/screens`，後面加 `dark` 是深色主題，再加名稱只畫那幾張。
- 改了 HTML 之後要重新截圖，用沒有視窗的 Chromium 或 Chrome：

```sh
chromium --headless=new --hide-scrollbars --window-size=1440,940 \
    --screenshot=main.png "file://$PWD/main.html"
```
