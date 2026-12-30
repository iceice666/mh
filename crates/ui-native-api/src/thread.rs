use anyhow::{anyhow, bail};
use gpui::{App, AsyncApp, Global, GraphicalEnvironment, QuitMode, Task, WindowingRequest};
use gpui_component::Theme;
use gpui_kit_assets::AllAssets;
use tokio::sync::{mpsc, oneshot, watch};

type Job = Box<dyn FnOnce(&mut App) + Send>;

/// The app loop has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the window system of mh has stopped")]
pub struct UiGone;

/// Sends work to the main thread. It works from any thread.
#[derive(Clone)]
pub struct UiThread {
    jobs: mpsc::UnboundedSender<Job>,
    /// gpui neither runs nor drops the jobs that are left when its loop ends, so a
    /// caller that only waited for its reply would wait for ever.
    ended: watch::Receiver<bool>,
    /// `false` in tests, whose platform has no display server.
    has_displays: bool,
}

/// The other end of [`UiThread`].
pub struct UiLoop {
    jobs: mpsc::UnboundedReceiver<Job>,
    ended: watch::Sender<bool>,
}

pub fn ui_thread() -> (UiThread, UiLoop) {
    let (send, jobs) = mpsc::unbounded_channel();
    let ended = watch::Sender::new(false);
    let thread = UiThread {
        jobs: send,
        ended: ended.subscribe(),
        has_displays: true,
    };
    (thread, UiLoop { jobs, ended })
}

impl UiThread {
    /// Runs `job` on the main thread, after the jobs that were sent before.
    pub fn send(&self, job: impl FnOnce(&mut App) + Send + 'static) {
        let _ = self.jobs.send(Box::new(job));
    }

    /// The same, and waits for the result.
    pub async fn run<R: Send + 'static>(
        &self,
        job: impl FnOnce(&mut App) -> R + Send + 'static,
    ) -> Result<R, UiGone> {
        self.run_task(|cx| Task::ready(job(cx))).await
    }

    /// The same for work that the main thread only starts.
    pub async fn run_task<R: 'static + Send>(
        &self,
        job: impl FnOnce(&mut App) -> Task<R> + Send + 'static,
    ) -> Result<R, UiGone> {
        let (reply, result) = oneshot::channel();
        self.send(move |cx| {
            let task = job(cx);
            cx.spawn(async move |_: &mut AsyncApp| {
                let _ = reply.send(task.await);
            })
            .detach();
        });
        self.unless_ended(result).await?.map_err(|_| UiGone)
    }

    /// Waits for something that the main thread will do.
    pub async fn unless_ended<R>(&self, work: impl Future<Output = R>) -> Result<R, UiGone> {
        let mut ended = self.ended.clone();
        tokio::select! {
            biased;
            _ = ended.wait_for(|ended| *ended) => Err(UiGone),
            result = work => Ok(result),
        }
    }

    /// For an app that a test made: [`UiThread::connect`] has nothing to do there.
    #[cfg(feature = "test-support")]
    pub fn without_displays(mut self) -> Self {
        self.has_displays = false;
        self
    }

    /// Connects to the display server that the environment names. gpui starts without
    /// one: if it connected by itself, a failure would be a panic, or a window that
    /// nobody can see.
    pub async fn connect(&self) -> anyhow::Result<()> {
        if !self.has_displays {
            return Ok(());
        }
        let connect = |cx: &mut App| {
            cx.request_windowing(WindowingRequest::Windowed(GraphicalEnvironment::detect()))
        };
        let result = self.run_task(connect).await?;
        result.map_err(|error| anyhow!("cannot open a window: {error:#}"))?;
        self.run(prepare).await?
    }

    /// Lets go of the display server. All windows must be closed.
    pub async fn disconnect(&self) {
        if self.has_displays {
            let disconnect = |cx: &mut App| cx.request_windowing(WindowingRequest::Headless);
            // It fails when there was no connection.
            let _ = self.run_task(disconnect).await;
        }
    }

    /// Ends the app loop. Everything that has to happen before the end of the process
    /// must have happened: on macOS, gpui ends the process here.
    pub fn quit(&self, code: u8) {
        self.send(move |cx| {
            // gpui always ends the process with 0.
            if code != 0 {
                std::process::exit(code.into());
            }
            cx.quit();
        });
    }
}

/// gpui panics when it draws text and has none of these.
const FONTS: [&str; 8] = [
    "Helvetica",
    "Segoe UI",
    "Ubuntu",
    "Adwaita Sans",
    "Cantarell",
    "Noto Sans",
    "DejaVu Sans",
    "Arial",
];

struct IsPrepared;

impl Global for IsPrepared {}

/// Prepares the components for the first window. Not at the start of the app loop: they
/// look for a font at once, and a machine without a display often has no font.
fn prepare(cx: &mut App) -> anyhow::Result<()> {
    if cx.has_global::<IsPrepared>() {
        return Ok(());
    }
    let names = cx.text_system().all_font_names();
    if !names.iter().any(|name| FONTS.contains(&name.as_str())) {
        let fonts = FONTS.join(", ");
        bail!("cannot open a window: it needs one of these fonts: {fonts}");
    }
    gpui_component::init(cx);
    Theme::sync_system_appearance(None, cx);
    cx.set_global(IsPrepared);
    Ok(())
}

impl UiLoop {
    /// Runs gpui on this thread, which must be the main one, until [`UiThread::quit`].
    pub fn run(self) {
        let ended = self.ended.clone();
        gpui_platform::application()
            .with_assets(AllAssets)
            // Not when the last window closes: `ui-shell` can open another one.
            .with_quit_mode(QuitMode::Explicit)
            .with_windowing(WindowingRequest::Headless)
            .run(|cx| self.attach(cx));
        ended.send_replace(true);
    }

    fn attach(self, cx: &mut App) {
        let Self { mut jobs, ended } = self;
        cx.spawn(async move |cx: &mut AsyncApp| {
            while let Some(job) = jobs.recv().await {
                cx.update(|cx| job(cx));
            }
            // Until here: when it is dropped, the loop counts as ended.
            drop(ended);
        })
        .detach();
    }

    /// Serves the [`UiThread`] in an app that a test made.
    #[cfg(feature = "test-support")]
    pub fn attach_to_test(self, cx: &mut App) {
        gpui_component::init(cx);
        Theme::sync_system_appearance(None, cx);
        self.attach(cx);
    }
}
