//! Probe: gpui on the main thread, tokio in the background.
//!
//! It plays through what plans/ui.md says `mh-cli`, `ui-shell` and a UI plugin
//! do, with stand-ins:
//!
//! - `main` starts a tokio runtime, then runs the gpui app on the main thread.
//! - A task on tokio (the "driver") stands for the mh runtime. It reaches the
//!   UI thread only through `UiThread`.
//! - It opens a window, streams text into it, closes it (= `ui-shell` is
//!   disposed), checks that the app loop is still there, opens a window again
//!   (= `ui-shell` is enabled again), and waits for the window to be closed
//!   from the UI side (= the user closes it). Then it shuts down and quits.
//!
//! Build and run it inside `nix-shell shell.nix`: gpui needs native
//! libraries that the repo's dev shell does not have yet.
//!
//!     cargo run -- [--quit-mode default|explicit] [--user-close self|wait]
//!                  [--start windowed|headless] [--expect-no-display]
//!                  [--hold-ms N] [--log FILE]
//!
//! `--start headless` starts gpui with no display server and asks for one
//! later, the way `ui-shell` would in its `apply`. A display server that
//! cannot be reached is then an error. Started windowed, gpui panics.

use std::{
    io::Write,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    thread::{self, ThreadId},
    time::{Duration, Instant},
};

use gpui::{
    App, AsyncApp, Bounds, Context, Global, GraphicalEnvironment, QuitMode, Task, TitlebarOptions,
    Window, WindowBounds, WindowHandle, WindowOptions, WindowingRequest, div, prelude::*, px, rgb,
    size,
};
use tokio::sync::{mpsc, oneshot, watch};

static START: OnceLock<Instant> = OnceLock::new();
static LOG: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();

fn log(line: impl AsRef<str>) {
    let at = START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0;
    let thread = thread::current();
    let text = format!(
        "[{at:8.1} ms] [{}] {}",
        thread.name().unwrap_or("?"),
        line.as_ref()
    );
    println!("{text}");
    if let Some(Some(file)) = LOG
        .get()
        .map(|f| f.lock().unwrap().as_ref().and_then(|f| f.try_clone().ok()))
    {
        let mut file = file;
        let _ = writeln!(file, "{text}");
    }
}

// ---------------------------------------------------------------------------
// UiThread: the only way from tokio to the gpui main thread.

type UiJob = Box<dyn FnOnce(&mut App) + Send>;

#[derive(Debug)]
struct UiGone;

#[derive(Clone)]
struct UiThread {
    jobs: mpsc::UnboundedSender<UiJob>,
    /// Becomes true when the app loop has ended. gpui does not drop the task
    /// that reads `jobs` at that moment, so a caller that only waited for its
    /// reply would wait for ever.
    ended: watch::Receiver<bool>,
}

impl UiThread {
    /// Runs `f` on the UI thread. Fails when the app loop has ended.
    async fn run<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut App) -> R + Send + 'static,
    ) -> Result<R, UiGone> {
        let mut ended = self.ended.clone();
        if *ended.borrow() {
            return Err(UiGone);
        }
        let (reply, result) = oneshot::channel();
        self.jobs
            .send(Box::new(move |cx| {
                let _ = reply.send(f(cx));
            }))
            .map_err(|_| UiGone)?;
        tokio::select! {
            result = result => result.map_err(|_| UiGone),
            _ = ended.wait_for(|ended| *ended) => Err(UiGone),
        }
    }
}

// ---------------------------------------------------------------------------
// What the UI thread tells the driver.

#[derive(Debug)]
enum UiEvent {
    /// gpui released the view: its state is about to be dropped.
    ViewReleased {
        label: String,
        arc_count_inside: usize,
    },
    WindowClosed {
        window: u64,
        by_request: bool,
        windows_left: usize,
    },
}

// ---------------------------------------------------------------------------
// The view, standing for a UI plugin's conversation view.

struct ChatView {
    label: String,
    text: String,
    tokens: usize,
    ticks: usize,
    renders: Arc<AtomicUsize>,
    /// Stands for the `Arc<dyn AgentService>` a real view holds.
    service: Arc<()>,
    /// A task on gpui's executor that belongs to the view.
    _ticker: Task<()>,
    /// Tokens sent straight from tokio, read by the view's own task.
    _reader: Task<()>,
}

/// Counts tasks that views started on gpui's executor and that are still alive.
struct AliveGuard(Arc<AtomicUsize>);

impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

struct ViewParts {
    label: String,
    renders: Arc<AtomicUsize>,
    service: Arc<()>,
    view_tasks: Arc<AtomicUsize>,
    tokens: mpsc::UnboundedReceiver<String>,
    events: mpsc::UnboundedSender<UiEvent>,
    factory_thread: Arc<Mutex<Option<ThreadId>>>,
}

impl ChatView {
    /// The View factory. It runs on the UI thread.
    fn build(parts: ViewParts, cx: &mut Context<Self>) -> Self {
        *parts.factory_thread.lock().unwrap() = Some(thread::current().id());

        let events = parts.events;
        let label = parts.label.clone();
        cx.on_release(move |view, _cx| {
            let _ = events.send(UiEvent::ViewReleased {
                label,
                arc_count_inside: Arc::strong_count(&view.service),
            });
        })
        .detach();

        let ticker = {
            let alive = parts.view_tasks.clone();
            alive.fetch_add(1, SeqCst);
            cx.spawn(async move |this, cx| {
                let _guard = AliveGuard(alive);
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                    let updated = this.update(cx, |view, cx| {
                        view.ticks += 1;
                        cx.notify();
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            })
        };

        let reader = {
            let alive = parts.view_tasks.clone();
            alive.fetch_add(1, SeqCst);
            let mut tokens = parts.tokens;
            cx.spawn(async move |this, cx| {
                let _guard = AliveGuard(alive);
                // A tokio channel awaited on gpui's executor: it needs no
                // tokio runtime, only a waker.
                while let Some(token) = tokens.recv().await {
                    let updated = this.update(cx, |view, cx| {
                        view.text.push_str(&token);
                        view.tokens += 1;
                        cx.notify();
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            })
        };

        ChatView {
            label: parts.label,
            text: String::new(),
            tokens: 0,
            ticks: 0,
            renders: parts.renders,
            service: parts.service,
            _ticker: ticker,
            _reader: reader,
        }
    }
}

impl Render for ChatView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.renders.fetch_add(1, SeqCst);
        div()
            .size_full()
            .bg(rgb(0x1e1e2e))
            .text_color(rgb(0xcdd6f4))
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_xl().child(self.label.clone()))
            .child(format!(
                "{} tokens from tokio, {} ticks of the view's own task",
                self.tokens, self.ticks
            ))
            .child(div().text_sm().child(self.text.clone()))
    }
}

// ---------------------------------------------------------------------------
// UI-thread state, standing for `ui-shell`.

#[derive(Default)]
struct Shell {
    window: Option<WindowHandle<ChatView>>,
    /// Set just before the shell closes its own window.
    closing_by_request: bool,
}

impl Global for Shell {}

/// What the driver keeps for one opened window.
struct Opened {
    window: u64,
    factory_thread: Option<ThreadId>,
    renders: Arc<AtomicUsize>,
    tokens: mpsc::UnboundedSender<String>,
}

struct Shared {
    events: mpsc::UnboundedSender<UiEvent>,
    service: Arc<()>,
    view_tasks: Arc<AtomicUsize>,
}

async fn open_window(ui: &UiThread, shared: &Shared, label: &str) -> Result<Opened, String> {
    let renders = Arc::new(AtomicUsize::new(0));
    let factory_thread = Arc::new(Mutex::new(None));
    let (tokens_tx, tokens_rx) = mpsc::unbounded_channel();
    let parts = ViewParts {
        label: label.to_owned(),
        renders: renders.clone(),
        service: shared.service.clone(),
        view_tasks: shared.view_tasks.clone(),
        tokens: tokens_rx,
        events: shared.events.clone(),
        factory_thread: factory_thread.clone(),
    };
    let title = label.to_owned();
    let (reply, opened) = oneshot::channel::<Result<u64, String>>();

    // Opening a window is asynchronous in gpui 0.3, so the job only starts
    // it; a task on the UI thread reports back.
    ui.run(move |cx| {
        let bounds = Bounds::centered(None, size(px(720.0), px(420.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let opening = cx.open_window(options, move |_window, cx| {
            cx.new(|cx| ChatView::build(parts, cx))
        });
        cx.spawn(async move |cx: &mut AsyncApp| {
            let result = match opening.await {
                Ok(handle) => {
                    cx.update(|cx| {
                        cx.global_mut::<Shell>().window = Some(handle);
                        cx.activate(true);
                    });
                    Ok(handle.window_id().as_u64())
                }
                Err(error) => Err(format!("{error:#}")),
            };
            let _ = reply.send(result);
        })
        .detach();
    })
    .await
    .map_err(|_| "the app loop is gone".to_owned())?;

    let window = opened
        .await
        .map_err(|_| "the app loop ended while the window was opening".to_owned())??;
    Ok(Opened {
        window,
        factory_thread: *factory_thread.lock().unwrap(),
        renders,
        tokens: tokens_tx,
    })
}

/// Asks gpui to connect to the display server the environment names, or to
/// let go of it. Fails while a window is open.
async fn request_windowing(ui: &UiThread, windowed: bool) -> Result<(), String> {
    let (reply, done) = oneshot::channel::<Result<(), String>>();
    ui.run(move |cx| {
        let request = if windowed {
            WindowingRequest::Windowed(GraphicalEnvironment::detect())
        } else {
            WindowingRequest::Headless
        };
        let switching = cx.request_windowing(request);
        cx.spawn(async move |_cx: &mut AsyncApp| {
            let _ = reply.send(switching.await.map_err(|error| format!("{error:#}")));
        })
        .detach();
    })
    .await
    .map_err(|_| "the app loop is gone".to_owned())?;
    done.await
        .map_err(|_| "the app loop ended during the switch".to_owned())?
}

/// What `ui-shell` does when it is disposed: close its window, nothing else.
async fn close_window(ui: &UiThread) -> Result<bool, UiGone> {
    ui.run(|cx| {
        let Some(handle) = cx.global::<Shell>().window else {
            return false;
        };
        cx.global_mut::<Shell>().closing_by_request = true;
        handle
            .update(cx, |_view, window, _cx| window.remove_window())
            .is_ok()
    })
    .await
}

struct Snapshot {
    windows: usize,
    tokens: usize,
    ticks: usize,
    text_len: usize,
}

async fn snapshot(ui: &UiThread) -> Result<Snapshot, UiGone> {
    ui.run(|cx| {
        let windows = cx.windows().len();
        let view = cx
            .global::<Shell>()
            .window
            .and_then(|handle| handle.read(cx).ok())
            .map(|view| (view.tokens, view.ticks, view.text.len()));
        let (tokens, ticks, text_len) = view.unwrap_or((0, 0, 0));
        Snapshot {
            windows,
            tokens,
            ticks,
            text_len,
        }
    })
    .await
}

// ---------------------------------------------------------------------------
// The driver: runs on tokio, stands for the mh runtime and its plugins.

#[derive(Default)]
struct Checks {
    list: Vec<(String, bool)>,
}

impl Checks {
    fn check(&mut self, what: impl Into<String>, held: bool) {
        let what = what.into();
        log(format!(
            "CHECK {} {what}",
            if held { "pass" } else { "FAIL" }
        ));
        self.list.push((what, held));
    }
}

#[derive(Clone, Copy, PartialEq)]
enum UserClose {
    /// The window closes itself after a moment, without the driver asking.
    Itself,
    /// Wait for somebody to close the window from outside.
    Wait,
}

struct Options {
    quit_mode: QuitMode,
    user_close: UserClose,
    hold: Duration,
    /// Start gpui headless and switch to windowed mode from the driver.
    start_headless: bool,
    /// The switch to windowed mode is expected to fail.
    expect_no_display: bool,
}

async fn wait_event(
    events: &mut mpsc::UnboundedReceiver<UiEvent>,
    limit: Duration,
) -> Option<UiEvent> {
    tokio::time::timeout(limit, events.recv())
        .await
        .ok()
        .flatten()
}

async fn driver(
    ui: UiThread,
    mut events: mpsc::UnboundedReceiver<UiEvent>,
    shared: Shared,
    main_thread: ThreadId,
    options: Options,
) -> Checks {
    let mut checks = Checks::default();
    log("driver: started on tokio");
    checks.check(
        "the driver runs on a tokio worker, not on the main thread",
        thread::current().id() != main_thread && tokio::runtime::Handle::try_current().is_ok(),
    );

    // 1. Work sent from tokio runs on the main thread.
    let ui_thread_id = ui.run(|_cx| thread::current().id()).await;
    checks.check(
        "a job sent through UiThread runs on the main thread",
        matches!(ui_thread_id, Ok(id) if id == main_thread),
    );
    let no_tokio_there = ui
        .run(|_cx| tokio::runtime::Handle::try_current().is_err())
        .await;
    log(format!(
        "the main thread has no tokio context of its own: {no_tokio_there:?}"
    ));
    if options.start_headless {
        let before = ui.run(|cx| cx.graphical_environment().is_some()).await;
        log(format!(
            "started headless; connected to a display server: {before:?}"
        ));
        let switched = request_windowing(&ui, true).await;
        log(format!("asked for windowed mode: {switched:?}"));
        if options.expect_no_display {
            let still_alive = ui.run(|_cx| ()).await.is_ok();
            checks.check(
                "a display server that cannot be reached is an error, and the app loop goes on",
                switched.is_err() && still_alive,
            );
            let _ = ui.run(|cx| cx.quit()).await;
            return checks;
        }
        checks.check(
            "a headless app can switch to windowed mode",
            switched.is_ok(),
        );
        if switched.is_err() {
            let _ = ui.run(|cx| cx.quit()).await;
            return checks;
        }
    }
    let windowed = ui
        .run(|cx| cx.graphical_environment().is_some())
        .await
        .unwrap_or(false);
    let named =
        std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some();
    log(format!(
        "gpui is connected to a display server: {windowed} (the environment names one: {named})"
    ));
    checks.check(
        "gpui reports a display server exactly when the environment names one",
        windowed == named,
    );
    let mut hops = Vec::new();
    for _ in 0..200 {
        let started = Instant::now();
        let _ = ui.run(|_cx| ()).await;
        hops.push(started.elapsed());
    }
    hops.sort();
    log(format!(
        "200 round trips tokio -> UI thread -> tokio with no window open: median {:.3} ms, max {:.3} ms",
        hops[100].as_secs_f64() * 1000.0,
        hops[199].as_secs_f64() * 1000.0
    ));

    // 2. Open a window (ui-shell's apply).
    let first = match open_window(&ui, &shared, "first window").await {
        Ok(opened) => opened,
        Err(error) => {
            log(format!("open_window failed: {error}"));
            checks.check("the first window opens", false);
            let _ = ui.run(|cx| cx.quit()).await;
            return checks;
        }
    };
    log(format!("window {} is open", first.window));
    checks.check("the first window opens", true);
    checks.check(
        "the View factory ran on the main thread",
        first.factory_thread == Some(main_thread),
    );

    // 3. Stream from tokio: half through UiThread jobs, half through a
    //    channel the view reads itself.
    for i in 0..100 {
        let token = format!("job{i} ");
        let _ = ui
            .run(move |cx| {
                if let Some(handle) = cx.global::<Shell>().window {
                    let _ = handle.update(cx, |view, _window, cx| {
                        view.text.push_str(&token);
                        view.tokens += 1;
                        cx.notify();
                    });
                }
            })
            .await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for i in 0..100 {
        let _ = first.tokens.send(format!("chan{i} "));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let state = snapshot(&ui).await.ok();
    let renders = first.renders.load(SeqCst);
    if let Some(state) = &state {
        log(format!(
            "after streaming: {} windows, {} tokens, {} bytes of text, {} ticks, {} renders",
            state.windows, state.tokens, state.text_len, state.ticks, renders
        ));
    }
    checks.check(
        "all 200 tokens sent from tokio reached the view",
        state.as_ref().is_some_and(|s| s.tokens == 200),
    );
    if windowed {
        checks.check("the view was drawn while the text arrived", renders >= 10);
    } else {
        log(format!(
            "no display server: the window exists but is not shown ({renders} renders)"
        ));
    }
    checks.check(
        "the view's own task on gpui's executor is running",
        state.as_ref().is_some_and(|s| s.ticks >= 5),
    );
    log(format!(
        "holding the window for {} ms (time for a screenshot)",
        options.hold.as_millis()
    ));
    tokio::time::sleep(options.hold).await;

    // 4. ui-shell is disposed: close the window, keep the app loop.
    log("closing the first window (ui-shell disposed)");
    let tasks_before = shared.view_tasks.load(SeqCst);
    let arc_before = Arc::strong_count(&shared.service);
    let asked = close_window(&ui).await;
    let arc_right_after = Arc::strong_count(&shared.service);
    log(format!(
        "close job returned {asked:?}; the service Arc has {arc_right_after} owners at that moment (before: {arc_before})"
    ));
    let mut released = None;
    let mut closed = None;
    let mut order = Vec::new();
    while released.is_none() || closed.is_none() {
        match wait_event(&mut events, Duration::from_secs(3)).await {
            Some(UiEvent::ViewReleased {
                label,
                arc_count_inside,
            }) => {
                order.push("view released");
                released = Some((label, arc_count_inside));
            }
            Some(UiEvent::WindowClosed {
                window,
                by_request,
                windows_left,
            }) => {
                order.push("window closed");
                closed = Some((window, by_request, windows_left));
            }
            None => break,
        }
    }
    log(format!("events after the close, in order: {order:?}"));
    log(format!(
        "view released: {released:?}; window closed: {closed:?}"
    ));
    checks.check(
        "gpui reports the window closed, and it was our own request",
        matches!(closed, Some((window, true, 0)) if window == first.window),
    );
    checks.check("gpui releases the view", released.is_some());
    // The release callback runs just before the view's state is dropped, so
    // ask the UI thread once more and then count.
    let _ = ui.run(|_cx| ()).await;
    let arc_after = Arc::strong_count(&shared.service);
    let tasks_after = shared.view_tasks.load(SeqCst);
    log(format!(
        "service Arc owners: {arc_before} with the view, {arc_after} after its release; view tasks alive: {tasks_before} -> {tasks_after}"
    ));
    checks.check(
        "after the release the view's Arc is given back",
        arc_before == 2 && arc_after == 1,
    );
    checks.check(
        "the view's tasks on gpui's executor ended with it",
        tasks_before == 2 && tasks_after == 0,
    );

    // ui-shell's undo, second half: let go of the display server.
    if options.start_headless {
        let back = request_windowing(&ui, false).await;
        let connected = ui.run(|cx| cx.graphical_environment().is_some()).await;
        log(format!(
            "asked for headless mode after closing the window: {back:?}; connected afterwards: {connected:?}"
        ));
        checks.check(
            "with its window closed the app can go back to headless",
            back.is_ok() && matches!(connected, Ok(false)),
        );
    }

    // 5. No window: is the app loop still there?
    let mut alive = 0;
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if ui.run(|cx| cx.windows().len()).await.ok() == Some(0) {
            alive += 1;
        }
    }
    log(format!(
        "with no window open, {alive} of 10 jobs over one second were answered"
    ));
    let loop_alive = alive == 10;
    checks.check("the app loop stays alive with no window", loop_alive);
    if !loop_alive {
        log("the app loop ended when its last window closed; stopping here");
        return checks;
    }

    // 6. ui-shell is enabled again: open a window again.
    if options.start_headless {
        let again = request_windowing(&ui, true).await;
        log(format!("asked for windowed mode again: {again:?}"));
        checks.check(
            "it can switch to windowed mode a second time",
            again.is_ok(),
        );
    }
    let second = match open_window(
        &ui,
        &shared,
        "second window, opened after the first was closed",
    )
    .await
    {
        Ok(opened) => opened,
        Err(error) => {
            log(format!("second open_window failed: {error}"));
            checks.check("a window opens again after the first was closed", false);
            let _ = ui.run(|cx| cx.quit()).await;
            return checks;
        }
    };
    log(format!("window {} is open", second.window));
    checks.check("a window opens again after the first was closed", true);
    for i in 0..60 {
        let _ = second.tokens.send(format!("again{i} "));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let state = snapshot(&ui).await.ok();
    let renders = second.renders.load(SeqCst);
    log(format!(
        "second window: {} tokens, {} renders",
        state.as_ref().map(|s| s.tokens).unwrap_or(0),
        renders
    ));
    checks.check(
        "the second window receives tokens",
        state
            .as_ref()
            .is_some_and(|s| s.tokens == 60 && s.windows == 1),
    );
    if windowed {
        checks.check("the second window is drawn", renders >= 5);
    }
    tokio::time::sleep(options.hold).await;

    // 7. The window is closed from the UI side, not by the driver.
    let limit = match options.user_close {
        UserClose::Itself => {
            log("the second window will close itself in 500 ms (stands for the user)");
            let _ = ui
                .run(|cx| {
                    cx.spawn(async move |cx: &mut AsyncApp| {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        cx.update(|cx| {
                            if let Some(handle) = cx.global::<Shell>().window {
                                let _ =
                                    handle.update(cx, |_view, window, _cx| window.remove_window());
                            }
                        });
                    })
                    .detach();
                })
                .await;
            Duration::from_secs(5)
        }
        UserClose::Wait => {
            log("WAITING: close the second window now (up to 120 s)");
            Duration::from_secs(120)
        }
    };
    let mut user_closed = false;
    let deadline = Instant::now() + limit;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match wait_event(&mut events, left).await {
            Some(UiEvent::WindowClosed {
                window,
                by_request,
                windows_left,
            }) => {
                log(format!(
                    "window {window} closed, by our request: {by_request}, windows left: {windows_left}"
                ));
                user_closed = window == second.window && !by_request;
                break;
            }
            Some(other) => log(format!("event: {other:?}")),
            None => break,
        }
    }
    checks.check(
        "a close that the shell did not ask for reaches the tokio side",
        user_closed,
    );

    // 8. mh-cli: Runtime::shutdown, then quit the app loop.
    log("shutting down the runtime stand-in (300 ms of work on tokio)");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let quit = ui.run(|cx| cx.quit()).await;
    log(format!("asked the app loop to quit: {quit:?}"));
    checks
}

// ---------------------------------------------------------------------------

fn parse_options() -> (Options, Option<String>) {
    let mut options = Options {
        quit_mode: QuitMode::Explicit,
        user_close: UserClose::Itself,
        hold: Duration::from_millis(500),
        start_headless: false,
        expect_no_display: false,
    };
    let mut log_file = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| panic!("{arg} needs a value"));
        match arg.as_str() {
            "--quit-mode" => {
                options.quit_mode = match value().as_str() {
                    "default" => QuitMode::Default,
                    "explicit" => QuitMode::Explicit,
                    other => panic!("unknown quit mode {other}"),
                }
            }
            "--user-close" => {
                options.user_close = match value().as_str() {
                    "self" => UserClose::Itself,
                    "wait" => UserClose::Wait,
                    other => panic!("unknown user-close mode {other}"),
                }
            }
            "--start" => {
                options.start_headless = match value().as_str() {
                    "windowed" => false,
                    "headless" => true,
                    other => panic!("unknown start mode {other}"),
                }
            }
            "--expect-no-display" => options.expect_no_display = true,
            "--hold-ms" => options.hold = Duration::from_millis(value().parse().expect("number")),
            "--log" => log_file = Some(value()),
            other => panic!("unknown argument {other}"),
        }
    }
    (options, log_file)
}

fn main() {
    START.get_or_init(Instant::now);
    let (options, log_file) = parse_options();
    let file = log_file.map(|path| std::fs::File::create(path).expect("create log file"));
    let _ = LOG.set(Mutex::new(file));

    let quit_mode = options.quit_mode;
    let start_headless = options.start_headless;
    log(format!(
        "main: quit mode {quit_mode:?}, start {}, WAYLAND_DISPLAY={:?}, DISPLAY={:?}",
        if start_headless {
            "headless"
        } else {
            "windowed"
        },
        std::env::var("WAYLAND_DISPLAY").ok(),
        std::env::var("DISPLAY").ok()
    ));

    // A probe must never hang: give up after three minutes.
    let finished = Arc::new(AtomicBool::new(false));
    {
        let finished = finished.clone();
        thread::Builder::new()
            .name("watchdog".into())
            .spawn(move || {
                thread::sleep(Duration::from_secs(180));
                if !finished.load(SeqCst) {
                    log("RESULT FAIL: still running after 180 s");
                    std::process::exit(3);
                }
            })
            .expect("watchdog");
    }

    // 1. tokio first, in the background.
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("tokio-worker")
        .enable_time()
        .build()
        .expect("tokio runtime");
    let main_thread = thread::current().id();
    let (jobs_tx, mut jobs_rx) = mpsc::unbounded_channel::<UiJob>();
    let (events_tx, events_rx) = mpsc::unbounded_channel::<UiEvent>();
    let shared = Shared {
        events: events_tx.clone(),
        service: Arc::new(()),
        view_tasks: Arc::new(AtomicUsize::new(0)),
    };
    let (ended_tx, ended_rx) = watch::channel(false);
    let raw_jobs = jobs_tx.clone();
    let ui = UiThread {
        jobs: jobs_tx,
        ended: ended_rx,
    };
    let late_ui = ui.clone();
    let driver = tokio.spawn(driver(ui, events_rx, shared, main_thread, options));
    log("main: tokio is running, starting gpui on the main thread");

    // 2. gpui on the main thread, until it quits.
    let app_started = Instant::now();
    let app = gpui_platform::application().with_quit_mode(quit_mode);
    let app = if start_headless {
        app.with_windowing(WindowingRequest::Headless)
    } else {
        app
    };
    app.run(move |cx: &mut App| {
        log("gpui: app loop started");
        cx.set_global(Shell::default());
        cx.on_window_closed(move |cx, window_id| {
            let shell = cx.global_mut::<Shell>();
            let by_request = std::mem::take(&mut shell.closing_by_request);
            if shell
                .window
                .is_some_and(|handle| handle.window_id() == window_id)
            {
                shell.window = None;
            }
            let _ = events_tx.send(UiEvent::WindowClosed {
                window: window_id.as_u64(),
                by_request,
                windows_left: cx.windows().len(),
            });
        })
        .detach();
        // The UI thread's end of UiThread.
        cx.spawn(async move |cx: &mut AsyncApp| {
            while let Some(job) = jobs_rx.recv().await {
                cx.update(|cx| job(cx));
            }
        })
        .detach();
    });
    log(format!(
        "main: Application::run returned after {:.0} ms",
        app_started.elapsed().as_secs_f64() * 1000.0
    ));

    // A job sent from now on can never run. Does the plain channel say so?
    let (ran_tx, ran_rx) = oneshot::channel::<()>();
    let accepted = raw_jobs
        .send(Box::new(move |_cx| {
            let _ = ran_tx.send(());
        }))
        .is_ok();
    let outcome =
        tokio.block_on(async { tokio::time::timeout(Duration::from_secs(1), ran_rx).await });
    log(format!(
        "a job put on the plain channel after the app loop ended: accepted: {accepted}; within 1 s: {}",
        match outcome {
            Ok(Ok(())) => "it ran",
            Ok(Err(_)) => "it was dropped, so the sender sees an error",
            Err(_) => "nothing: it neither ran nor was dropped",
        }
    ));
    // So the owner of the loop has to say that it ended.
    ended_tx.send_replace(true);
    let late = tokio.block_on(async {
        tokio::time::timeout(Duration::from_secs(1), late_ui.run(|_cx| ())).await
    });
    let late_fails_fast = matches!(late, Ok(Err(UiGone)));
    log(format!(
        "CHECK {} after the loop ended, UiThread fails at once instead of hanging",
        if late_fails_fast { "pass" } else { "FAIL" }
    ));

    // 3. Collect the driver's verdict and stop tokio.
    let checks =
        tokio.block_on(async { tokio::time::timeout(Duration::from_secs(10), driver).await });
    let stopping = Instant::now();
    tokio.shutdown_timeout(Duration::from_secs(3));
    log(format!(
        "main: tokio stopped in {:.0} ms",
        stopping.elapsed().as_secs_f64() * 1000.0
    ));
    finished.store(true, SeqCst);

    let code = match checks {
        Ok(Ok(mut checks)) => {
            checks.list.push((
                "UiThread fails after the loop ended".into(),
                late_fails_fast,
            ));
            let failed = checks.list.iter().filter(|(_, held)| !held).count();
            log(format!(
                "RESULT {}: {} checks, {failed} failed",
                if failed == 0 { "PASS" } else { "FAIL" },
                checks.list.len()
            ));
            if failed == 0 { 0 } else { 1 }
        }
        Ok(Err(error)) => {
            log(format!("RESULT FAIL: the driver task ended badly: {error}"));
            1
        }
        Err(_) => {
            log("RESULT FAIL: the driver did not finish within 10 s of the app loop ending");
            1
        }
    };
    std::process::exit(code);
}
