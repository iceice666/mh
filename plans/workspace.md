# 工作區和終端機

步驟 7 的兩個可遠端 contract：`WorkspaceService` 給檔案和 git，`TerminalService` 給終端機。這一份都還沒實作，裡面的簽名是草案。

Review、Files 和終端機三塊面板的事都在 agent 那一端做，視窗只是 client。所以 `desktop` 和 `remote` 用同一組 UI 插件，跟對話一樣。

兩個 contract 都只依賴 `contracts/session`。`RequestKey` 因此從 `contracts/agent` 搬到 `contracts/session`。

## WorkspaceService

在 `contracts/workspace`，名稱是 `workspace.service`，由 `workspace-git` 提供。

```rust
#[async_trait]
pub trait WorkspaceService: Send + Sync {
    // 檔案。路徑都相對於 session 的 cwd。
    async fn list(&self, session: SessionId, dir: PathBuf) -> Result<Vec<Entry>>;
    async fn read(&self, session: SessionId, path: PathBuf) -> Result<FileText>;
    async fn read_image(&self, session: SessionId, path: PathBuf) -> Result<FileImage>;
    /// 用名稱的片段找檔案，給輸入框的 `@` 用。
    async fn find(&self, session: SessionId, query: String, limit: u32)
        -> Result<Vec<PathBuf>>;

    // git。不是 repo 時 `status` 回傳 None，其餘的回傳 `NotARepo`。
    async fn status(&self, session: SessionId) -> Result<Option<RepoStatus>>;
    async fn changes(&self, session: SessionId, scope: Scope) -> Result<Vec<Change>>;
    async fn diff(&self, session: SessionId, scope: Scope, path: PathBuf)
        -> Result<FileDiff>;
    async fn revert(&self, session: SessionId, what: Revert) -> Result<()>;
    async fn commit(&self, session: SessionId, message: String, paths: Vec<PathBuf>)
        -> Result<CommitId>;
    /// 工作目錄有變動時送一個訊號，不帶內容。
    async fn watch(&self, session: SessionId) -> Result<BoxStream<()>>;

    // Worktree。`repo` 是 agent 那台機器上的目錄，不屬於任何 session。
    async fn branches(&self, repo: PathBuf) -> Result<Vec<Branch>>;
    async fn create_worktree(&self, repo: PathBuf, base: String, key: RequestKey)
        -> Result<Worktree>;
    async fn list_worktrees(&self) -> Result<Vec<Worktree>>;
    async fn remove_worktree(&self, path: PathBuf, force: bool) -> Result<()>;

    // 步驟 8，見「還原檔案」。
    async fn restore(&self, session: SessionId, to: RestorePoint) -> Result<SnapshotId>;
}

pub enum Scope {
    Uncommitted,       // HEAD，對現在的工作目錄
    Branch,            // 這個分支分出來的地方，對現在的工作目錄
    Turn(TurnId),      // 那個 turn 開始之前，對它結束的時候；turn 還在跑就對現在
    SinceTurn(TurnId), // 那個 turn 開始之前，對現在的工作目錄
    LastTurn,          // 最近一個有改到檔案的 turn 的 `Turn`；Review 的「Last turn」用它
}

pub enum Revert {
    File { scope: Scope, path: PathBuf },
    Hunk { scope: Scope, path: PathBuf, hunk: Hunk },
    All { scope: Scope },
}
```

範圍：

- 帶著 `session` 的呼叫都限制在那個 session 的 `cwd` 底下，mh 自己的四個目錄一律拒絕。檢查跟 [`tool-fs`](agent.md#預設的-agent-loop) 完全相同，那段程式搬到 `crates/fs-confine` 讓兩邊共用。
- [`list_directories`](agent.md#agentservice) 只給目錄的名稱，所以它可以列任何目錄。這個 contract 給得出檔案的內容，所以不讓 client 指定任意的路徑。
- 模型呼叫不到這個 contract。裡面會改東西的呼叫是使用者自己按的，不經過核准。

檔案：

- `list` 一次最多 2000 個項目（建議值）。被 `.gitignore` 排除的照樣列出，另外標明，讓 UI 能畫成灰色。
- `read` 只回傳文字，最多 1 MB（建議值），超過就截斷並標明。不是 UTF-8 的檔案只回傳種類和大小。
- 聊天視窗用 `read_image` 讀 Markdown 裡的圖片。依檔頭辨識 PNG、JPEG、GIF 和 WebP，超過 8 MiB 就拒絕，不截斷。只有走 RPC 時才轉成 base64。
- `find` 照 `.gitignore` 略過，最多 50 個結果（建議值）。
- `watch` 的訊號不帶內容，也沒有 `seq`。Client 收到後重新要它正在看的東西；重新訂閱之後也自己重新要一次。變動之後等 300 毫秒才送（建議值），所以一次存很多檔案只會有一個訊號。

git：

- `workspace-git` 呼叫那台機器上的 `git`，不連結函式庫，所以使用者的設定、hook 和簽章都照常。找不到 `git` 時，git 的呼叫回傳 `NoGit`，檔案的呼叫照常。
- 讀狀態和 diff 的命令帶 `--no-optional-locks`，不寫 index，才不會跟 agent 正在跑的 git 命令搶鎖。
- `changes` 的每一筆有路徑、種類（新增、修改、刪除、改名）和增減的行數。
- `diff` 回傳一段一段的 hunk，每一行帶著新舊兩邊的行號。Binary 和太大的檔案只回傳摘要。
- `Branch` 的比較基準：mh 開的 worktree 用開的時候選的分支；其餘的用 `origin/HEAD`。兩個都沒有時不提供這個範圍。
- `revert` 把檔案或一段 hunk 改回範圍起點的內容，新增的檔案刪掉。Hunk 套不回去時回傳錯誤，不動檔案。它不能復原，所以視窗要再確認一次。
- `commit` 只提交選的路徑，不 push。Hook 失敗時錯誤帶著它的輸出。
- Stage、push、pull 和切換分支都不在這個 contract 裡。這些用終端機，或交給 agent。

## 快照

「上一個 turn 改了什麼」要知道 turn 開始之前的樣子。這件事[以 git 為主](decisions.md#2026-12-30-重新設計-gui-之後)：`tool-fs` 在寫入前自己留一份的話，`shell` 改的檔案抓不到。

- `workspace-git` 監聽 `tool.before`，在一個 turn 裡第一個有副作用的呼叫執行之前記一個快照。它的優先權排在 `approval-default` 後面，所以被拒絕的呼叫不會白記一次。沒有副作用的 turn 不記。
- Turn 結束時再記一個。`agent-default` 為此多發一個通知事件 `turn.end`，帶著 session、turn 和結果。
- 快照是一個 git tree，存在 mh 資料目錄的 `snapshots/` 裡另一個 git 目錄，用 `--git-dir` 和 `--work-tree` 指過去。使用者的 `.git`、index 和 stash 都不動。
- 每個 `cwd` 一個這樣的 git 目錄。Ref 是 `refs/mh/<session>/<turn>/before` 和 `after`。
- 不是 git repo 的目錄也能用，因為快照不靠使用者的 repo。
- `.gitignore` 照做：被排除的檔案不進快照，所以 `target/` 這種目錄不會被複製，也不會被還原。Agent 改了被排除的檔案時，Review 看不到。
- 單一檔案超過 10 MB 就跳過；檔案超過 50,000 個時放棄這次快照，Review 的「Last turn」顯示原因（都是建議值）。不是 repo 的大目錄，例如家目錄，就會這樣。git 沒有照大小略過的設定，所以 `workspace-git` 先列出檔案、自己看大小，把太大的寫進影子目錄的 `info/exclude`。
- 第一次要讀整個工作目錄，之後只處理變動的檔案。[實測](milestones.md#影子-git-目錄的快照的結果)：50,000 個小檔案第一次 4 秒，之後每次 0.1 秒；mh 自己的 repo 第一次 0.1 秒。
- 影子目錄設 `core.bigFileThreshold = 1`，新的內容寫進一個 pack，不然第一次要 16 秒。讀 diff 的命令要把這個設定蓋回去，不然每個檔案都被當成 binary。
- 使用者 repo 的 `.git/info/exclude` 跟著 git 目錄走，影子目錄讀不到。每次快照之前把它抄過去。
- 工作目錄裡面另一個 repo 只記成一個指到 commit 的項目，它裡面沒提交的修改看不到。Submodule 也是這樣。
- 快照在 mh 自己的資料目錄裡，`tool-fs` 碰不到，所以模型改不了它。
- Session 刪掉時，它的 ref 跟著刪掉。沒有 ref 指到的物件由 `git gc` 清掉，`workspace-git` 啟動時跑一次。

## 還原檔案

步驟 8。

```rust
pub enum RestorePoint {
    BeforeTurn(TurnId),   // 那個 turn 開始之前
    Snapshot(SnapshotId), // 上一次還原之前的樣子
}
```

- `restore` 把工作目錄改回指定的快照：之後新增的檔案刪掉，改過和刪掉的改回去，被 `.gitignore` 排除的不動。
- 還原之前先記一個快照，並回傳它的 id。用它再呼叫一次 `restore`，就復原了這次還原。
- 那個 turn 沒有記快照時，用它之後的第一個快照。沒有副作用的 turn 沒有改檔案，所以兩者相同。
- 使用者自己在這段時間改的檔案也會被改回去。視窗先用 `changes` 的 `SinceTurn` 列出會變的檔案，確認之後才還原。
- 只動檔案，不動對話。要連對話一起回去，另外用 [fork](agent.md#fork)。
- Session 正在跑 turn 時回傳 `WorkspaceError::Busy`。

## Worktree

- 新的 session 選了「開一個新的 worktree」時，視窗先呼叫 `create_worktree`，再開 session：`cwd` 是回傳的路徑，[`project`](agent.md#agentservice) 是原本的 repo。清單因此把它歸在原本的 repo 底下，[記住的核准規則](agent.md#模式和記住的規則)也跟那個 repo 共用。
- Worktree 放在 `$XDG_DATA_HOME/mh-worktrees/<repo 的名稱>/<名稱>`，預設是 `~/.local/share/mh-worktrees/`。它在 mh 自己的四個目錄之外，所以 `tool-fs` 照常能讀寫，不用開例外。
- `base` 是一個分支的名稱。新的分支從它分出來，名稱是 `mh/` 加一段隨機的短字串。`base` 也是 Review 的「Branch」範圍的比較基準。
- `key` 讓重送的請求不會多開一個。
- `remove_worktree` 只收 mh 自己開的 worktree。有沒提交的修改時回傳錯誤，`force` 是 `true` 才照樣移除。分支不刪。
- 封存或刪除 session 不會自動移除它的 worktree。設定的 Worktrees 那一頁列出每一個，並標出沒有 session 在用的。
- `repo` 不是 git repo 時 `branches` 回傳 `NotARepo`，視窗就不顯示分支和 worktree 的選項。

## TerminalService

在 `contracts/terminal`，名稱是 `terminal.service`，由 `terminal-pty` 提供。

```rust
#[async_trait]
pub trait TerminalService: Send + Sync {
    /// 在 `cwd` 開一個使用者的 shell。
    async fn open(&self, cwd: PathBuf, size: TermSize, key: RequestKey)
        -> Result<TerminalId>;
    async fn list(&self) -> Result<Vec<TerminalInfo>>;
    async fn write(&self, terminal: TerminalId, data: Bytes) -> Result<()>;
    async fn resize(&self, terminal: TerminalId, size: TermSize) -> Result<()>;
    async fn close(&self, terminal: TerminalId) -> Result<()>;
    /// 先送一份畫面的快照，再送之後的輸出。
    async fn subscribe(&self, terminal: TerminalId) -> Result<BoxStream<TermItem>>;
}

pub enum TermItem {
    /// 一串能重畫出目前畫面和回捲內容的位元組，以及它是照什麼大小寫的。
    Snapshot { size: TermSize, data: Bytes },
    Output(Bytes),
    /// 另一個 client 改了大小。
    Resized(TermSize),
    Exited(Option<i32>),
}
```

- 這是使用者自己的終端機：`$SHELL` 的 login shell，環境變數跟 mh 的一樣。它不經過核准，不受 `cwd` 的限制，模型呼叫不到它。
- 它等於給連得上的人一個 shell。能連上的人本來就能叫 agent 跑命令再自己核准，所以權限沒有變多；但 `terminal.service` 要明確寫在[匯出清單](remote.md#兩個插件)裡才有。
- 終端機屬於 agent 那一端的 process，不屬於連線。斷線或關掉視窗之後它還在，重連後用 `list` 找回來。mh 結束時全部關掉。同時最多 16 個（建議值）。
- 輸出沒有 `seq`。每次訂閱先送一份快照，跟 [`UiFeed`](remote.md#訊息格式) 一樣。`terminal-pty` 自己留著終端機的狀態來產生快照，回捲留 10,000 行（建議值）。
- 快照帶著格子的大小，因為同一串位元組在別的大小下會折在別的地方。Client 先把自己的格子改成那個大小再餵進去。[實測](milestones.md#終端機的元件的結果)：回捲全滿時快照是 1 MB，產生要 15 毫秒。
- 程式問終端機的問題由 `terminal-pty` 這一端回答。視窗那一端解析同一串輸出時也會得到答案，要丟掉，不然程式收到兩次。
- 捲動的範圍、tab 的位置和字元集進不了快照。
- Client 太慢、送出佇列滿了時，中間的輸出丟掉，改送一份新的快照。
- `Bytes` 在 JSON 裡是 base64。
- 兩個 client 可以訂閱同一個終端機，都看得到輸出，也都能打字。大小以最後一次 `resize` 為準。
- PTY 用 `portable-pty`，終端機的狀態用 `alacritty_terminal`，兩個都[試過](milestones.md#終端機的元件的結果)了。Windows 跟[其他地方](profiles.md#檔案位置)一樣不支援。

## 三個 UI 插件

`ui-review`，在 `sidebar.right`：

- 上面選範圍：Uncommitted、Last turn、Branch。不是 repo 時只有 Last turn。
- 列出修改過的檔案和增減的行數，點了顯示 diff，用 GPUI Kit 的 `diff` 元件。
- 每個檔案和每一段 hunk 可以還原，要再確認一次。
- 選了幾行可以留言。留言用 [`UiShell::insert`](ui.md#視窗的版面) 交給輸入框，跟下一則訊息一起送出，模型收到檔案、行號和留言。
- Commit 時輸入訊息、選檔案，預設全選。
- 收到 `watch` 的訊號，或正在看的 session 有 turn 結束時，重新整理。
- 它另外在 `titlebar` 顯示分支，是 mh 開的 worktree 時標出來。

`ui-files`，在 `sidebar.right`：

- 上面是檔案樹，下面唯讀地顯示選中的檔案，有語法上色。
- 「加到對話」用 `insert` 把路徑放進輸入框。
- 不能編輯。要改檔案就叫 agent 改，或用自己的編輯器。

`ui-terminal`，在 `panel.bottom`：

- 一個終端機一個分頁。新的終端機開在正在看的 session 的 `cwd`。
- 用 `alacritty_terminal` 解析輸出，自己用 gpui 畫，[實驗](milestones.md#終端機的元件的結果)說這樣行。寬的字元要自己一段、畫在格子的位置上。
- 選取的文字可以用 `insert` 送進輸入框。
- Shell 結束後分頁留著，顯示結束的狀態。
- Server 沒有匯出 `terminal.service` 時，面板顯示說明。`ui-review` 和 `ui-files` 遇到沒有 `workspace.service` 也一樣。
