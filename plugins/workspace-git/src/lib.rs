//! The files, the git repository and the snapshots of a session, for the panels of the
//! window.
//!
//! The specification is `plans/workspace.md`.

mod diff;
mod files;
mod git;
mod snapshot;
mod watch;
mod worktree;

use std::collections::{HashMap, HashSet};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Context as _;
use contract_agent::{SessionEvent, TurnEnd};
use contract_session::{RequestKey, Seq, SessionId, SessionStore, TurnId};
use contract_tools::{APPROVAL_PRIORITY, ToolBefore};
use contract_workspace::{
    Branch, Change, ChangeKind, ChangeStream, CommitId, FileDiff, FileImage, FileText, Listing,
    MAX_FOUND, RepoStatus, RestorePoint, Result, Revert, Scope, SnapshotId, WorkspaceError,
    WorkspaceService, Worktree,
};
use fs_confine::{Access, Confine};
use mh_core::{Context, HandlerOpts, Intercept, Manifest, Plugin, async_trait};

use crate::git::{EMPTY_TREE, Runner, SLOW};
use crate::snapshot::{Moment, Snapshots};
use crate::worktree::Worktrees;

/// After the approval: a call that the user rejects is no reason for a snapshot.
const SNAPSHOT_PRIORITY: i32 = APPROVAL_PRIORITY + 100;

/// The most files without a commit whose lines are counted for a list of changes.
const MAX_NEW_FILES: usize = 2000;

pub struct WorkspaceGit {
    data: PathBuf,
    worktrees: PathBuf,
    denied: Vec<PathBuf>,
    run: Runner,
}

impl WorkspaceGit {
    /// `data` is the data directory of mh: it gets the snapshots and the list of the
    /// worktrees. `worktrees` is where new worktrees go. `denied` are the directories
    /// of mh itself, which nothing here opens.
    pub fn new(data: PathBuf, worktrees: PathBuf, denied: Vec<PathBuf>) -> Self {
        Self {
            data,
            worktrees,
            denied,
            run: Runner::default(),
        }
    }

    /// Gives every git that the plugin starts these variables too. A test uses it to
    /// keep the settings of the person who runs it out of the result.
    pub fn with_git_env(mut self, env: Vec<(String, String)>) -> Self {
        self.run.env = env;
        self
    }
}

struct Service {
    run: Runner,
    store: Arc<dyn SessionStore>,
    confine: Arc<Confine>,
    snapshots: Snapshots,
    worktrees: Worktrees,
    /// The working directory of each session that was asked about.
    cwds: Mutex<HashMap<SessionId, PathBuf>>,
    /// The turns that have a snapshot from before, or tried to get one.
    turns: Mutex<HashSet<TurnId>>,
}

/// The two states of the files that a scope compares.
enum Compare {
    /// A commit or a tree of the repository of the user, with the files as they are.
    Files { base: String },
    /// Two snapshots.
    Trees {
        dir: PathBuf,
        old: String,
        new: String,
    },
}

fn internal(error: impl std::fmt::Display) -> WorkspaceError {
    WorkspaceError::Internal(error.to_string())
}

/// Runs work on the files off the threads that serve the other requests.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T> {
    let done = tokio::task::spawn_blocking(work).await.map_err(internal)?;
    done.map_err(files::error)
}

#[async_trait]
impl Plugin for WorkspaceGit {
    fn manifest(&self) -> Manifest {
        Manifest::new("workspace-git")
            .requires::<dyn SessionStore>()
            .provides::<dyn WorkspaceService>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let store = ctx.require::<dyn SessionStore>()?;
        let confine = Confine::new(&self.denied).context("cannot prepare the directories of mh")?;
        let (data, dir) = (self.data.clone(), self.worktrees.clone());
        let worktrees = tokio::task::spawn_blocking(move || Worktrees::load(&data, dir)).await??;
        let service = Arc::new(Service {
            run: self.run.clone(),
            store: store.clone(),
            confine: Arc::new(confine),
            snapshots: Snapshots::new(self.run.clone(), self.data.join("snapshots"), &self.denied),
            worktrees,
            cwds: Mutex::default(),
            turns: Mutex::default(),
        });

        let before = service.clone();
        let opts = HandlerOpts {
            priority: SNAPSHOT_PRIORITY,
            // The first snapshot of a large directory takes its time.
            timeout: None,
        };
        ctx.on_with::<ToolBefore>(opts, move |event: ToolBefore| {
            let service = before.clone();
            async move {
                if event.effect.is_some() && event.is_approved() {
                    service.before(&event.session, &event.turn).await;
                }
                Ok(Intercept::Continue(event))
            }
        })?;
        let after = service.clone();
        let opts = HandlerOpts {
            priority: 0,
            timeout: Some(SLOW),
        };
        ctx.on_with::<TurnEnd>(opts, move |event: Arc<TurnEnd>| {
            let service = after.clone();
            async move {
                service.after(&event.session, &event.turn).await;
                Ok(())
            }
        })?;

        // The snapshots of the sessions that were deleted since the last start.
        let cleaner = service.clone();
        ctx.spawn(async move {
            let Ok(heads) = cleaner.store.heads().await else {
                return;
            };
            let there: HashSet<SessionId> = heads.into_iter().map(|head| head.session).collect();
            cleaner
                .snapshots
                .clean(|session| there.contains(session))
                .await;
        })?;
        ctx.provide::<dyn WorkspaceService>(service)?;
        Ok(())
    }
}

impl Service {
    /// The working directory of a session, from the first event of its log.
    async fn cwd(&self, session: &SessionId) -> Result<PathBuf> {
        let cwds = || self.cwds.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cwd) = cwds().get(session) {
            return Ok(cwd.clone());
        }
        let first = self.store.read(session, 0, 1).await.map_err(internal)?;
        let created = first.into_iter().next().and_then(|stored| {
            SessionEvent::from_stored(&stored.kind, stored.json)
                .ok()
                .flatten()
        });
        let Some(SessionEvent::SessionCreated { cwd, .. }) = created else {
            return Err(WorkspaceError::NotFound("session".to_string()));
        };
        cwds().insert(session.clone(), cwd.clone());
        Ok(cwd)
    }

    /// Whether the newest turn of the session has no end yet. The log says so: from
    /// its end backwards, the first event of a turn is its start or its end.
    async fn runs_a_turn(&self, session: &SessionId) -> Result<bool> {
        const CHUNK: Seq = 256;
        let heads = self.store.heads().await.map_err(internal)?;
        let head = heads.into_iter().find(|head| head.session == *session);
        let mut end = head.map_or(0, |head| head.last_seq);
        while end > 0 {
            let start = end.saturating_sub(CHUNK);
            let read = self.store.read(session, start, (end - start) as u32).await;
            for stored in read.map_err(internal)?.into_iter().rev() {
                match stored.kind.as_str() {
                    SessionEvent::TURN_STARTED => return Ok(true),
                    SessionEvent::TURN_ENDED => return Ok(false),
                    _ => {}
                }
            }
            end = start;
        }
        Ok(false)
    }

    /// Before the first call of a turn that changes something.
    async fn before(&self, session: &SessionId, turn: &TurnId) {
        let is_first = {
            let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
            turns.insert(turn.clone())
        };
        if !is_first {
            return;
        }
        let taken = match self.cwd(session).await {
            Ok(cwd) => {
                self.snapshots
                    .record(&cwd, session, turn, Moment::Before)
                    .await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = taken {
            // The call runs anyway: the user asked for it.
            tracing::warn!(%session, %turn, %error, "there is no snapshot of this turn");
        }
    }

    async fn after(&self, session: &SessionId, turn: &TurnId) {
        let had_calls = {
            let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
            turns.remove(turn)
        };
        if !had_calls {
            return;
        }
        let Ok(cwd) = self.cwd(session).await else {
            return;
        };
        // Without the one from before, the one from after says nothing.
        let before = self
            .snapshots
            .tree(&cwd, session, turn, Moment::Before)
            .await;
        if !matches!(before, Ok(Some(_))) {
            return;
        }
        let taken = self
            .snapshots
            .record(&cwd, session, turn, Moment::After)
            .await;
        if let Err(error) = taken {
            tracing::warn!(%session, %turn, %error, "there is no snapshot of the end of this turn");
        }
    }

    /// The path of a request, checked: relative to the working directory, without
    /// symlinks, and not in a directory of mh.
    async fn locate(&self, cwd: &Path, path: &Path) -> Result<String> {
        let given = files::relative(path)?.to_string();
        let (confine, cwd) = (self.confine.clone(), cwd.to_path_buf());
        let real = blocking(move || confine.locate(&cwd, &given)).await?;
        let real = real.to_str().map(str::to_string);
        real.ok_or_else(|| WorkspaceError::Invalid("the path is not UTF-8".to_string()))
    }

    /// Whether the working directory is in a repository.
    async fn top(&self, cwd: &Path) -> Result<Option<PathBuf>> {
        let top = self
            .run
            .git(cwd)
            .reading()
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .await?;
        Ok(top.is_ok().then(|| PathBuf::from(top.text())))
    }

    /// What a branch is compared with: where mh started its worktree, or else the main
    /// branch of the remote.
    async fn base(&self, cwd: &Path, top: &Path) -> Result<Option<String>> {
        if let Some(worktree) = self.worktrees.at(top) {
            return Ok(Some(worktree.base));
        }
        let remote = self
            .run
            .git(cwd)
            .reading()
            .args(["rev-parse", "--abbrev-ref", "origin/HEAD"]);
        let remote = remote.output().await?;
        Ok(remote
            .is_ok()
            .then(|| remote.text())
            .filter(|name| !name.is_empty()))
    }

    async fn compare(&self, session: &SessionId, cwd: &Path, scope: &Scope) -> Result<Compare> {
        let turn = match scope {
            Scope::Uncommitted | Scope::Branch => {
                let top = self.top(cwd).await?.ok_or(WorkspaceError::NotARepo)?;
                if *scope == Scope::Uncommitted {
                    // A repository without a commit has no HEAD yet.
                    let head = self.run.git(cwd).reading().args([
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        "HEAD",
                    ]);
                    let base = if head.output().await?.is_ok() {
                        "HEAD"
                    } else {
                        EMPTY_TREE
                    };
                    return Ok(Compare::Files {
                        base: base.to_string(),
                    });
                }
                let nothing = || {
                    let why = "there is nothing to compare this branch with";
                    WorkspaceError::NoScope(why.to_string())
                };
                let base = self.base(cwd, &top).await?.ok_or_else(nothing)?;
                let fork = self
                    .run
                    .git(cwd)
                    .reading()
                    .args(["merge-base", "HEAD", &base])
                    .output()
                    .await?;
                return match fork.is_ok() {
                    true => Ok(Compare::Files { base: fork.text() }),
                    false => Err(nothing()),
                };
            }
            Scope::Turn(turn) | Scope::SinceTurn(turn) => turn.clone(),
            Scope::LastTurn => {
                let last = self.snapshots.last_turn(cwd, session).await?;
                last.ok_or_else(|| {
                    let why = self.snapshots.any_problem();
                    let none = "no turn of this session has changed a file yet";
                    WorkspaceError::NoScope(why.unwrap_or_else(|| none.to_string()))
                })?
            }
        };
        let old = self
            .snapshots
            .tree(cwd, session, &turn, Moment::Before)
            .await?;
        let old = old.ok_or_else(|| {
            let why = self.snapshots.problem(&turn);
            let none = "this turn changed no file";
            WorkspaceError::NoScope(why.unwrap_or_else(|| none.to_string()))
        })?;
        let end = match scope {
            Scope::SinceTurn(_) => None,
            _ => {
                self.snapshots
                    .tree(cwd, session, &turn, Moment::After)
                    .await?
            }
        };
        // A turn that still runs is compared with now.
        let new = match end {
            Some(end) => end,
            None => self.snapshots.take(cwd).await?,
        };
        Ok(Compare::Trees {
            dir: self.snapshots.git_dir(cwd),
            old,
            new,
        })
    }

    /// `git diff` of the two sides, with these arguments after the options that are
    /// always there.
    fn diff_of(&self, compare: &Compare, cwd: &Path, more: &[&str]) -> git::Git {
        let call = match compare {
            Compare::Files { base } => {
                let call = self.run.git(cwd).reading().arg("diff").arg(base);
                // Only what is below the working directory, with paths from there.
                call.arg("--relative")
            }
            // The setting that makes snapshots fast would make every file binary here.
            Compare::Trees { dir, old, new } => self
                .run
                .shadow(dir, cwd)
                .args(["-c", "core.bigFileThreshold=512m", "diff"])
                .args([old, new]),
        };
        call.args(diff::PLAIN).args(more)
    }

    /// The files that git does not know yet, which `git diff` leaves out.
    async fn new_files(&self, cwd: &Path) -> Result<Vec<String>> {
        let listed = self
            .run
            .git(cwd)
            .reading()
            .args(["ls-files", "--others", "--exclude-standard", "-z"])
            .run()
            .await?;
        Ok(listed.names())
    }

    async fn changes_of(&self, compare: &Compare, cwd: &Path) -> Result<Vec<Change>> {
        let names = self
            .diff_of(compare, cwd, &["--name-status", "-z"])
            .run()
            .await?;
        let counts = self
            .diff_of(compare, cwd, &["--numstat", "-z"])
            .run()
            .await?;
        let mut changes = diff::changes(&names.stdout, &counts.stdout);
        if let Compare::Files { .. } = compare {
            let mut new = self.new_files(cwd).await?;
            new.truncate(MAX_NEW_FILES);
            let (confine, dir) = (self.confine.clone(), cwd.to_path_buf());
            let counted = tokio::task::spawn_blocking(move || {
                let count = |path: String| {
                    let text = files::read(&confine, &dir, &path).ok();
                    let lines = match &text {
                        Some(FileText::Text { text, .. }) => Some(text.lines().count() as u32),
                        _ => None,
                    };
                    Change {
                        path: PathBuf::from(path),
                        kind: ChangeKind::Added,
                        added: lines.unwrap_or(0),
                        removed: 0,
                        is_binary: lines.is_none(),
                    }
                };
                new.into_iter().map(count).collect::<Vec<_>>()
            });
            changes.extend(counted.await.map_err(internal)?);
        }
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(changes)
    }

    /// Puts files back as they were at the start of a scope.
    async fn revert_files(&self, compare: &Compare, cwd: &Path, changes: &[Change]) -> Result<()> {
        let text = |path: &Path| path.to_string_lossy().into_owned();
        // A file that was not there is removed. For a rename, also the new name.
        let mut gone: Vec<String> = Vec::new();
        let mut back: Vec<String> = Vec::new();
        for change in changes {
            match &change.kind {
                ChangeKind::Added => gone.push(text(&change.path)),
                ChangeKind::Renamed { from } => {
                    gone.push(text(&change.path));
                    back.push(text(from));
                }
                ChangeKind::Modified | ChangeKind::Deleted => back.push(text(&change.path)),
            }
        }
        if !back.is_empty() {
            let paths: Vec<u8> = back
                .iter()
                .flat_map(|path| [path.as_bytes(), b"\0"].concat())
                .collect();
            let restore = match compare {
                // The index goes back too, or the change would still be staged.
                Compare::Files { base } if base == "HEAD" => {
                    self.run
                        .git(cwd)
                        .args(["restore", "--source=HEAD", "--staged", "--worktree"])
                }
                Compare::Files { base } => self
                    .run
                    .git(cwd)
                    .arg("restore")
                    .arg(format!("--source={base}"))
                    .arg("--worktree"),
                Compare::Trees { dir, old, .. } => self
                    .run
                    .shadow(dir, cwd)
                    .arg("restore")
                    .arg(format!("--source={old}"))
                    .arg("--worktree"),
            };
            restore
                .args(["--pathspec-from-file=-", "--pathspec-file-nul"])
                .input(paths)
                .run()
                .await?;
        }
        if !gone.is_empty() {
            if let Compare::Files { .. } = compare {
                // It can be in the index. An error means that it is not.
                let paths: Vec<u8> = gone
                    .iter()
                    .flat_map(|path| [path.as_bytes(), b"\0"].concat())
                    .collect();
                let _ = self
                    .run
                    .git(cwd)
                    .args(["rm", "--cached", "--quiet", "--ignore-unmatch"])
                    .args(["--pathspec-from-file=-", "--pathspec-file-nul"])
                    .input(paths)
                    .output()
                    .await;
            }
            let (confine, dir) = (self.confine.clone(), cwd.to_path_buf());
            blocking(move || {
                for path in gone {
                    match confine.remove(&dir, &path) {
                        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                            return Err(error);
                        }
                        _ => {}
                    }
                }
                Ok(())
            })
            .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl WorkspaceService for Service {
    async fn list(&self, session: SessionId, dir: PathBuf) -> Result<Listing> {
        let cwd = self.cwd(&session).await?;
        let dir = files::relative(&dir)?.to_string();
        let (confine, root, of) = (self.confine.clone(), cwd.clone(), dir.clone());
        let mut listing = blocking(move || files::list(&confine, &root, &of)).await?;
        // What git leaves out is still listed, with a mark.
        let path = |name: &str| match dir.as_str() {
            "." => name.to_string(),
            dir => format!("{}/{name}", dir.trim_end_matches('/')),
        };
        let names: Vec<u8> = listing
            .entries
            .iter()
            .flat_map(|entry| [path(&entry.name).as_bytes(), b"\0"].concat())
            .collect();
        let ignored = self
            .run
            .git(&cwd)
            .reading()
            .args(["check-ignore", "-z", "--stdin"])
            .input(names);
        if let Ok(ignored) = ignored.output().await
            && ignored.is_ok()
        {
            let ignored: HashSet<String> = ignored.names().into_iter().collect();
            for entry in &mut listing.entries {
                entry.ignored = ignored.contains(&path(&entry.name));
            }
        }
        Ok(listing)
    }

    async fn read(&self, session: SessionId, path: PathBuf) -> Result<FileText> {
        let cwd = self.cwd(&session).await?;
        let path = files::relative(&path)?.to_string();
        let confine = self.confine.clone();
        blocking(move || files::read(&confine, &cwd, &path)).await
    }

    async fn read_image(&self, session: SessionId, path: PathBuf) -> Result<FileImage> {
        let cwd = self.cwd(&session).await?;
        let path = files::relative(&path)?.to_string();
        let confine = self.confine.clone();
        blocking(move || files::read_image(&confine, &cwd, &path)).await
    }

    async fn find(&self, session: SessionId, query: String, limit: u32) -> Result<Vec<PathBuf>> {
        let cwd = self.cwd(&session).await?;
        let limit = limit.clamp(1, MAX_FOUND) as usize;
        let paths = match self.top(&cwd).await {
            Ok(Some(_)) => {
                let listed = self
                    .run
                    .git(&cwd)
                    .reading()
                    .args([
                        "ls-files",
                        "--cached",
                        "--others",
                        "--exclude-standard",
                        "-z",
                    ])
                    .run()
                    .await?;
                listed.names()
            }
            // The same rules without a repository, and also without git: nothing then.
            Ok(None) => self.snapshots.files(&cwd).await?,
            Err(error) => return Err(error),
        };
        // git also knows files that are gone, so there is room for those.
        let found = files::find(paths, &query, limit * 2);
        let there = found.into_iter().filter(|path| cwd.join(path).exists());
        Ok(there.take(limit).collect())
    }

    async fn status(&self, session: SessionId) -> Result<Option<RepoStatus>> {
        let cwd = self.cwd(&session).await?;
        let Some(top) = self.top(&cwd).await? else {
            return Ok(None);
        };
        let branch =
            self.run
                .git(&cwd)
                .reading()
                .args(["symbolic-ref", "--short", "--quiet", "HEAD"]);
        let branch = branch.output().await?;
        Ok(Some(RepoStatus {
            branch: branch.is_ok().then(|| branch.text()),
            base: self.base(&cwd, &top).await?,
            is_mh_worktree: self.worktrees.at(&top).is_some(),
            root: top,
        }))
    }

    async fn changes(&self, session: SessionId, scope: Scope) -> Result<Vec<Change>> {
        let cwd = self.cwd(&session).await?;
        let compare = self.compare(&session, &cwd, &scope).await?;
        self.changes_of(&compare, &cwd).await
    }

    async fn diff(&self, session: SessionId, scope: Scope, path: PathBuf) -> Result<FileDiff> {
        let cwd = self.cwd(&session).await?;
        let real = self.locate(&cwd, &path).await?;
        let compare = self.compare(&session, &cwd, &scope).await?;
        if let Compare::Files { .. } = compare
            && self.new_files(&cwd).await?.contains(&real)
        {
            let (confine, dir, of) = (self.confine.clone(), cwd.clone(), real.clone());
            let text = blocking(move || files::read(&confine, &dir, &of)).await?;
            let text = match &text {
                FileText::Text { text, .. } => Some(text.as_str()),
                FileText::Binary { .. } => None,
            };
            return Ok(diff::all_new(path, text));
        }
        // With the old name of a renamed file, git shows what changed in it.
        let changes = self.changes_of(&compare, &cwd).await?;
        let from = changes.iter().find_map(|change| match &change.kind {
            ChangeKind::Renamed { from } if change.path == Path::new(&real) => {
                Some(from.to_string_lossy().into_owned())
            }
            _ => None,
        });
        let mut more = vec!["--unified=3", "--", real.as_str()];
        more.extend(from.as_deref());
        let out = self.diff_of(&compare, &cwd, &more).run().await?;
        Ok(diff::hunks(path, &String::from_utf8_lossy(&out.stdout)))
    }

    async fn revert(&self, session: SessionId, what: Revert) -> Result<()> {
        let cwd = self.cwd(&session).await?;
        match what {
            Revert::All { scope } => {
                let compare = self.compare(&session, &cwd, &scope).await?;
                let changes = self.changes_of(&compare, &cwd).await?;
                self.revert_files(&compare, &cwd, &changes).await
            }
            Revert::File { scope, path } => {
                let real = self.locate(&cwd, &path).await?;
                let compare = self.compare(&session, &cwd, &scope).await?;
                let changes = self.changes_of(&compare, &cwd).await?;
                let change = changes.into_iter().find(|c| c.path == Path::new(&real));
                let change = change.ok_or_else(|| {
                    WorkspaceError::Conflict("this file has no change in this scope".to_string())
                })?;
                self.revert_files(&compare, &cwd, &[change]).await
            }
            Revert::Hunk { path, hunk, .. } => {
                let real = self.locate(&cwd, &path).await?;
                let confine = self.confine.clone();
                let done = blocking(move || {
                    let mut file = confine.open(&cwd, &real, Access::Change)?;
                    let mut text = String::new();
                    file.read_to_string(&mut text)?;
                    let Some(before) = diff::without(&text, &hunk) else {
                        return Ok(false);
                    };
                    file.seek(SeekFrom::Start(0))?;
                    file.set_len(0)?;
                    file.write_all(before.as_bytes())?;
                    Ok(true)
                });
                match done.await {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(WorkspaceError::Conflict(
                        "the lines of this change are not in the file any more".to_string(),
                    )),
                    Err(WorkspaceError::NotFound(_)) => Err(WorkspaceError::Conflict(
                        "the file is gone: put back the whole file".to_string(),
                    )),
                    Err(error) => Err(error),
                }
            }
        }
    }

    async fn commit(
        &self,
        session: SessionId,
        message: String,
        paths: Vec<PathBuf>,
    ) -> Result<CommitId> {
        let cwd = self.cwd(&session).await?;
        if message.trim().is_empty() {
            return Err(WorkspaceError::Invalid("the message is empty".to_string()));
        }
        if paths.is_empty() {
            return Err(WorkspaceError::Invalid("no file is chosen".to_string()));
        }
        self.top(&cwd).await?.ok_or(WorkspaceError::NotARepo)?;
        let mut real = Vec::new();
        for path in &paths {
            real.push(self.locate(&cwd, path).await?);
        }
        // A new file has to be known first. The commit then takes these paths as they
        // are, and nothing else that is staged.
        self.run
            .git(&cwd)
            .args(["add", "--"])
            .args(&real)
            .run()
            .await?;
        self.run
            .git(&cwd)
            .args(["commit", "--quiet", "--only", "--message", &message, "--"])
            .args(&real)
            .slow()
            .run()
            .await?;
        let head = self
            .run
            .git(&cwd)
            .reading()
            .args(["rev-parse", "HEAD"])
            .run()
            .await?;
        Ok(CommitId(head.text()))
    }

    async fn restore(&self, session: SessionId, to: RestorePoint) -> Result<SnapshotId> {
        let cwd = self.cwd(&session).await?;
        if self.runs_a_turn(&session).await? {
            return Err(WorkspaceError::Busy);
        }
        let old = match &to {
            RestorePoint::BeforeTurn(turn) => {
                let tree = self.snapshots.before_or_next(&cwd, &session, turn).await?;
                let nothing = "mh has no snapshot of the files from that time";
                tree.ok_or_else(|| WorkspaceError::NoScope(nothing.to_string()))?
            }
            RestorePoint::Snapshot(id) => {
                let tree = self.snapshots.saved(&cwd, &session, &id.0).await?;
                tree.ok_or_else(|| WorkspaceError::NotFound("snapshot".to_string()))?
            }
        };
        // The files as they are now are kept first, so that this can be taken back.
        let new = self.snapshots.save(&cwd, &session).await?;
        let compare = Compare::Trees {
            dir: self.snapshots.git_dir(&cwd),
            old,
            new: new.clone(),
        };
        let changes = self.changes_of(&compare, &cwd).await?;
        self.revert_files(&compare, &cwd, &changes).await?;
        Ok(SnapshotId(new))
    }

    async fn watch(&self, session: SessionId) -> Result<ChangeStream> {
        let cwd = self.cwd(&session).await?;
        Ok(watch::changes(cwd))
    }

    async fn branches(&self, repo: PathBuf) -> Result<Vec<Branch>> {
        let repo = directory(&repo)?;
        let listed = self
            .run
            .git(&repo)
            .reading()
            .args([
                "for-each-ref",
                "--format=%(HEAD)%(refname:short)",
                "refs/heads",
            ])
            .run()
            .await?;
        let branch = |line: &str| Branch {
            is_current: line.starts_with('*'),
            name: line[1..].to_string(),
        };
        let lines = listed.text();
        Ok(lines
            .lines()
            .filter(|line| line.len() > 1)
            .map(branch)
            .collect())
    }

    async fn create_worktree(
        &self,
        repo: PathBuf,
        base: String,
        key: RequestKey,
    ) -> Result<Worktree> {
        if let Some(made) = self.worktrees.for_key(&key) {
            return Ok(made.worktree);
        }
        let repo = directory(&repo)?;
        let top = self.top(&repo).await?.ok_or(WorkspaceError::NotARepo)?;
        let branch = format!("refs/heads/{base}");
        let known =
            self.run
                .git(&top)
                .reading()
                .args(["rev-parse", "--verify", "--quiet", &branch]);
        if base.starts_with('-') || !known.output().await?.is_ok() {
            return Err(WorkspaceError::Invalid(format!(
                "there is no branch `{base}`"
            )));
        }
        let name: String = uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(8)
            .collect();
        let of_repo = top.file_name().unwrap_or(top.as_os_str());
        let parent = self.worktrees.dir.join(of_repo);
        tokio::fs::create_dir_all(&parent).await.map_err(internal)?;
        let path = parent.join(&name);
        let new_branch = format!("mh/{name}");
        self.run
            .git(&top)
            .args(["worktree", "add", "--quiet", "-b", &new_branch])
            .arg(&path)
            .arg(&base)
            .slow()
            .run()
            .await?;
        let worktree = Worktree {
            path: std::fs::canonicalize(&path).unwrap_or(path),
            repo: top,
            branch: new_branch,
            base,
        };
        let (kept, worktrees) = (worktree.clone(), &self.worktrees);
        worktrees.add(kept, key).map_err(internal)?;
        Ok(worktree)
    }

    async fn list_worktrees(&self) -> Result<Vec<Worktree>> {
        Ok(self.worktrees.list())
    }

    async fn remove_worktree(&self, path: PathBuf, force: bool) -> Result<()> {
        let real = std::fs::canonicalize(&path).unwrap_or(path);
        let worktree = self.worktrees.at(&real);
        let worktree = worktree.ok_or_else(|| WorkspaceError::NotFound("worktree".to_string()))?;
        if real.exists() {
            let mut remove = self.run.git(&worktree.repo).args(["worktree", "remove"]);
            if force {
                remove = remove.arg("--force");
            }
            let removed = remove.arg(&real).output().await?;
            if !removed.is_ok() {
                return Err(match git::refused(&removed) {
                    // Changes that would be lost.
                    WorkspaceError::Git(said) if said.contains("--force") => {
                        WorkspaceError::Conflict(said)
                    }
                    other => other,
                });
            }
        }
        self.worktrees.forget(&real).map_err(internal)
    }
}

/// A directory on this machine that a request names.
fn directory(path: &Path) -> Result<PathBuf> {
    let invalid = |why: &str| WorkspaceError::Invalid(format!("{}: {why}", path.display()));
    if !path.is_absolute() {
        return Err(invalid("the path is not absolute"));
    }
    let real = std::fs::canonicalize(path).map_err(|error| invalid(&error.to_string()))?;
    match real.is_dir() {
        true => Ok(real),
        false => Err(invalid("not a directory")),
    }
}
