//! One terminal of the agent: its screen in the window, and the work on tokio that
//! brings the output from the Service and the keys and the size to it.

use std::sync::Arc;
use std::time::Duration;

use contract_terminal::{
    Bytes, MAX_WRITE, TermItem, TermSize, TerminalError, TerminalId, TerminalService,
};
use futures_util::StreamExt as _;
use term_screen::alacritty::grid::Scroll;
use term_screen::{Screen, Size};
use tokio::sync::{mpsc, watch};
use ui_native_api::on_runtime;

/// Before something that failed with the connection is tried again.
pub const RETRY: Duration = Duration::from_secs(2);

/// How long the size must stay the same before the shell hears of it. A user who drags
/// a border makes many sizes.
const SETTLE: Duration = Duration::from_millis(80);

/// The window does not get more than this many pieces of output behind. A Service that
/// cannot deliver drops output and sends the screen as it is then.
const BUFFER: usize = 1024;

/// What the work on tokio tells the tab.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Item(TermItem),
    /// Nothing comes after this.
    Ended,
    /// The subscription did not start.
    Failed(TerminalError),
    /// Whether what the user typed arrived: with an error, it is lost.
    Typed(Option<TerminalError>),
}

/// How a terminal ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The shell ended, with this status if it has one.
    Exited(Option<i32>),
    /// The Service has no such terminal any more: the server started again, for
    /// example.
    Gone,
}

/// The ends that the work on tokio reads.
pub struct Ends {
    keys: mpsc::UnboundedReceiver<Vec<u8>>,
    sizes: watch::Receiver<Option<TermSize>>,
}

pub struct Tab {
    pub id: TerminalId,
    /// The number in its name. It stays while the view lives.
    pub number: usize,
    pub screen: Screen,
    pub end: Option<End>,
    /// Why the last keys did not arrive.
    lost: Option<String>,
    /// Why no output arrives.
    trouble: Option<String>,
    keys: mpsc::UnboundedSender<Vec<u8>>,
    sizes: watch::Sender<Option<TermSize>>,
}

fn grid(size: TermSize) -> Size {
    Size {
        columns: size.columns as usize,
        lines: size.lines as usize,
    }
}

impl Tab {
    /// A tab with an empty screen. The first item of the subscription fills it.
    pub fn new(id: TerminalId, number: usize, size: TermSize) -> (Self, Ends) {
        let (keys, typed) = mpsc::unbounded_channel();
        let (sizes, wanted) = watch::channel(None);
        let tab = Self {
            id,
            number,
            screen: Screen::new(grid(size.clamped())),
            end: None,
            lost: None,
            trouble: None,
            keys,
            sizes,
        };
        let ends = Ends {
            keys: typed,
            sizes: wanted,
        };
        (tab, ends)
    }

    pub fn take(&mut self, event: Event) {
        match event {
            Event::Item(item) => {
                self.trouble = None;
                match item {
                    // The bytes draw the screen on a terminal of this size that is new.
                    TermItem::Snapshot { size, data } => {
                        self.screen = Screen::new(grid(size));
                        self.screen.feed(&data.0);
                    }
                    TermItem::Output(bytes) => self.screen.feed(&bytes.0),
                    TermItem::Resized(size) => self.screen.resize(grid(size)),
                    TermItem::Exited(status) => self.end = Some(End::Exited(status)),
                }
                // The side of the agent has answered the questions of the program
                // already. A second answer would look like keys of the user.
                self.screen.replies();
            }
            // After `Exited` the end of the stream says nothing new.
            Event::Ended => self.end = self.end.or(Some(End::Gone)),
            Event::Failed(TerminalError::NotFound) => self.end = Some(End::Gone),
            Event::Failed(error) => self.trouble = Some(error.to_string()),
            Event::Typed(failed) => self.lost = failed.map(|error| error.to_string()),
        }
    }

    pub fn is_live(&self) -> bool {
        self.end.is_none()
    }

    /// `Terminal 2`. The tab and its buttons are named after it.
    pub fn name(&self) -> String {
        format!("Terminal {}", self.number)
    }

    /// What the program says about itself, or the name of the tab.
    pub fn title(&self) -> String {
        let title = self.screen.title().filter(|title| !title.trim().is_empty());
        title.unwrap_or_else(|| self.name())
    }

    /// What the user has to know besides the screen: how the terminal ended, or what
    /// does not work.
    pub fn state(&self) -> Option<String> {
        match (self.end, &self.lost, &self.trouble) {
            (Some(End::Exited(Some(status))), ..) => Some(format!("Exited with status {status}")),
            (Some(End::Exited(None)), ..) => Some("Ended".to_string()),
            (Some(End::Gone), ..) => {
                Some("The terminal is gone: the agent does not have it any more.".to_string())
            }
            (None, Some(lost), _) => Some(format!("What you typed was not sent: {lost}")),
            (None, None, Some(trouble)) => Some(format!("No output arrives: {trouble}")),
            (None, None, None) => None,
        }
    }

    /// Sends bytes to the program, in the order of the calls.
    pub fn send(&self, bytes: Vec<u8>) {
        if self.is_live() && !bytes.is_empty() {
            // An error means that the plugin stops.
            let _ = self.keys.send(bytes);
        }
    }

    /// Sends what the user typed. The screen goes back to the newest lines, where the
    /// answer of the program appears.
    pub fn typed(&mut self, bytes: Vec<u8>) {
        if self.is_live() && !bytes.is_empty() {
            self.screen.term.selection = None;
            self.screen.term.scroll_display(Scroll::Bottom);
            self.send(bytes);
        }
    }

    /// Asks for this size, if the window did not ask for it already. The screen here
    /// changes when the Service says that the terminal has the size.
    pub fn fit(&self, size: TermSize) {
        if !self.is_live() {
            return;
        }
        self.sizes.send_if_modified(|wanted| {
            let is_new = *wanted != Some(size);
            *wanted = Some(size);
            is_new
        });
    }
}

/// Starts the work of a tab as a task of the plugin. It ends when the receiver is
/// dropped.
pub fn connect(
    plugin: &mh_core::Context,
    terminals: Arc<dyn TerminalService>,
    id: TerminalId,
    ends: Ends,
) -> mpsc::Receiver<Event> {
    let (send, events) = mpsc::channel(BUFFER);
    let closed = send.clone();
    let work = async move {
        tokio::select! {
            () = run(terminals, id, ends, send) => {}
            () = closed.closed() => {}
        }
    };
    drop(on_runtime(plugin, work));
    events
}

/// The three jobs of a tab. They end when the tab is dropped.
async fn run(
    terminals: Arc<dyn TerminalService>,
    id: TerminalId,
    ends: Ends,
    send: mpsc::Sender<Event>,
) {
    tokio::join!(
        follow(&terminals, &id, &send),
        write(&terminals, &id, ends.keys, &send),
        resize(&terminals, &id, ends.sizes),
    );
}

/// Brings the output. The stream of a server continues by itself after the connection
/// was lost, with a new snapshot. Only the first subscription can fail.
async fn follow(terminals: &Arc<dyn TerminalService>, id: &TerminalId, send: &mpsc::Sender<Event>) {
    loop {
        match terminals.subscribe(id.clone()).await {
            Ok(mut items) => {
                while let Some(item) = items.next().await {
                    if send.send(Event::Item(item)).await.is_err() {
                        return;
                    }
                }
                let _ = send.send(Event::Ended).await;
                return;
            }
            Err(error) => {
                let is_for_now = matches!(error, TerminalError::Transport(_));
                if send.send(Event::Failed(error)).await.is_err() || !is_for_now {
                    return;
                }
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

/// Sends what the user types, one call after the other, so that the order stays.
async fn write(
    terminals: &Arc<dyn TerminalService>,
    id: &TerminalId,
    mut keys: mpsc::UnboundedReceiver<Vec<u8>>,
    send: &mpsc::Sender<Event>,
) {
    let mut has_failed = false;
    while let Some(mut bytes) = keys.recv().await {
        // What was typed during the last call goes in one call.
        while bytes.len() < MAX_WRITE {
            match keys.try_recv() {
                Ok(more) => bytes.extend(more),
                Err(_) => break,
            }
        }
        let mut failed = None;
        for part in bytes.chunks(MAX_WRITE) {
            // A call that failed is not made again: nobody knows whether the keys
            // arrived, and keys that arrive twice are worse than keys that are lost.
            if let Err(error) = terminals.write(id.clone(), Bytes(part.to_vec())).await {
                failed = Some(error);
                break;
            }
        }
        // The tab only has to hear when something changes.
        if failed.is_some() || has_failed {
            has_failed = failed.is_some();
            if send.send(Event::Typed(failed)).await.is_err() {
                return;
            }
        }
    }
}

/// Gives the terminal the size that the window wants. The same size twice does no
/// harm, so this is tried again when the connection failed.
async fn resize(
    terminals: &Arc<dyn TerminalService>,
    id: &TerminalId,
    mut sizes: watch::Receiver<Option<TermSize>>,
) {
    while sizes.changed().await.is_ok() {
        loop {
            tokio::time::sleep(SETTLE).await;
            let Some(size) = *sizes.borrow_and_update() else {
                break;
            };
            match terminals.resize(id.clone(), size).await {
                Err(TerminalError::Transport(_)) => tokio::time::sleep(RETRY).await,
                // Another error stays: a terminal that ended has no size.
                _ => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use contract_terminal::{RequestKey, TermStream, TerminalInfo};
    use futures_util::stream;
    use mh_core::async_trait;

    use super::*;

    const SIZE: TermSize = TermSize {
        columns: 20,
        lines: 4,
    };

    fn id() -> TerminalId {
        TerminalId("t".into())
    }

    fn output(text: &str) -> Event {
        Event::Item(TermItem::Output(text.into()))
    }

    #[test]
    fn a_snapshot_takes_the_place_of_the_screen() {
        let (mut tab, _ends) = Tab::new(id(), 1, SIZE);
        tab.take(output("old line\r\n"));
        assert_eq!(tab.screen.text()[0], "old line");
        let size = TermSize {
            columns: 30,
            lines: 5,
        };
        let data = "\x1b]0;the title\x07new line".into();
        tab.take(Event::Item(TermItem::Snapshot { size, data }));
        assert_eq!(tab.screen.text(), ["new line", "", "", "", ""]);
        assert_eq!(tab.screen.size.columns, 30);
        assert_eq!(tab.title(), "the title");
        tab.take(output(" and more"));
        assert_eq!(tab.screen.text()[0], "new line and more");
        tab.take(Event::Item(TermItem::Resized(SIZE)));
        assert_eq!((tab.screen.size.columns, tab.screen.size.lines), (20, 4));
        assert_eq!((tab.state(), tab.is_live()), (None, true));
    }

    #[test]
    fn the_window_does_not_answer_the_program() {
        let (mut tab, _ends) = Tab::new(id(), 1, SIZE);
        // The program asks where the cursor is.
        tab.take(output("\x1b[6n"));
        assert!(tab.screen.replies().is_empty());
    }

    #[test]
    fn how_a_terminal_ends() {
        let (mut tab, _ends) = Tab::new(id(), 2, SIZE);
        assert_eq!(
            (tab.name(), tab.title()),
            ("Terminal 2".into(), "Terminal 2".into())
        );
        tab.take(Event::Item(TermItem::Exited(Some(3))));
        // The stream ends after that, which says nothing new.
        tab.take(Event::Ended);
        assert_eq!(tab.state().as_deref(), Some("Exited with status 3"));
        assert!(!tab.is_live());

        let (mut tab, _ends) = Tab::new(id(), 1, SIZE);
        tab.take(Event::Item(TermItem::Exited(None)));
        assert_eq!(tab.state().as_deref(), Some("Ended"));

        for gone in [Event::Ended, Event::Failed(TerminalError::NotFound)] {
            let (mut tab, _ends) = Tab::new(id(), 1, SIZE);
            tab.take(output("still here"));
            tab.take(gone);
            assert!(tab.state().unwrap().starts_with("The terminal is gone"));
            assert_eq!(tab.screen.text()[0], "still here");
        }
    }

    #[test]
    fn what_does_not_work_for_now() {
        let (mut tab, _ends) = Tab::new(id(), 1, SIZE);
        tab.take(Event::Failed(TerminalError::Transport("no link".into())));
        assert_eq!(tab.state().as_deref(), Some("No output arrives: no link"));
        assert!(tab.is_live());
        tab.take(output("x"));
        assert_eq!(tab.state(), None);
        tab.take(Event::Typed(Some(TerminalError::Transport("cut".into()))));
        let lost = "What you typed was not sent: cut";
        assert_eq!(tab.state().as_deref(), Some(lost));
        tab.take(Event::Typed(None));
        assert_eq!(tab.state(), None);
    }

    /// A Service that keeps what it was asked, and fails the calls that the test names.
    #[derive(Default)]
    struct Fake {
        written: Mutex<Vec<String>>,
        resized: Mutex<Vec<TermSize>>,
        /// The calls of `write` and `resize` that fail with the connection, counted
        /// from 0 for each of the two.
        cut: Vec<usize>,
        subscribed: Mutex<usize>,
        items: Mutex<Vec<Result<Vec<TermItem>, TerminalError>>>,
    }

    #[async_trait]
    impl TerminalService for Fake {
        async fn open(
            &self,
            _: PathBuf,
            _: TermSize,
            _: RequestKey,
        ) -> Result<TerminalId, TerminalError> {
            Ok(id())
        }

        async fn list(&self) -> Result<Vec<TerminalInfo>, TerminalError> {
            Ok(Vec::new())
        }

        async fn write(&self, _: TerminalId, data: Bytes) -> Result<(), TerminalError> {
            // The user types on while a call is on its way.
            tokio::time::sleep(Duration::from_millis(10)).await;
            let mut written = self.written.lock().unwrap();
            written.push(String::from_utf8(data.0).unwrap());
            match self.cut.contains(&(written.len() - 1)) {
                true => Err(TerminalError::Transport("cut".into())),
                false => Ok(()),
            }
        }

        async fn resize(&self, _: TerminalId, size: TermSize) -> Result<(), TerminalError> {
            let mut resized = self.resized.lock().unwrap();
            resized.push(size);
            match self.cut.contains(&(resized.len() - 1)) {
                true => Err(TerminalError::Transport("cut".into())),
                false => Ok(()),
            }
        }

        async fn close(&self, _: TerminalId) -> Result<(), TerminalError> {
            Ok(())
        }

        async fn subscribe(&self, _: TerminalId) -> Result<TermStream, TerminalError> {
            *self.subscribed.lock().unwrap() += 1;
            let mut items = self.items.lock().unwrap();
            match items.is_empty() {
                true => Ok(stream::pending().boxed()),
                false => Ok(stream::iter(items.remove(0)?).boxed()),
            }
        }
    }

    fn started(fake: Fake) -> (Arc<Fake>, Tab, mpsc::Receiver<Event>) {
        let fake = Arc::new(fake);
        let (tab, ends) = Tab::new(id(), 1, SIZE);
        let (send, events) = mpsc::channel(BUFFER);
        tokio::spawn(run(fake.clone(), id(), ends, send));
        (fake, tab, events)
    }

    #[tokio::test(start_paused = true)]
    async fn keys_arrive_in_their_order_and_never_twice() {
        let fake = Fake {
            cut: vec![1],
            ..Fake::default()
        };
        let (fake, mut tab, mut events) = started(fake);
        tab.typed(b"a".to_vec());
        tokio::time::sleep(Duration::from_millis(1)).await;
        // These wait for the first call, and go together.
        tab.typed(b"b".to_vec());
        tab.typed(b"c".to_vec());
        let failed = events.recv().await;
        let cut = TerminalError::Transport("cut".into());
        assert_eq!(failed, Some(Event::Typed(Some(cut))));
        tab.typed(b"d".to_vec());
        // The next call works: the tab hears that the trouble is over.
        assert_eq!(events.recv().await, Some(Event::Typed(None)));
        // `bc` was asked once, though the call failed.
        assert_eq!(*fake.written.lock().unwrap(), ["a", "bc", "d"]);
        tab.typed(b"e".to_vec());
        tokio::time::sleep(Duration::from_secs(1)).await;
        // Nothing to say while it works.
        assert!(events.try_recv().is_err());

        // A terminal that ended takes no keys.
        tab.take(Event::Item(TermItem::Exited(Some(0))));
        tab.typed(b"f".to_vec());
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(fake.written.lock().unwrap().len(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn the_terminal_gets_the_last_size() {
        let fake = Fake {
            cut: vec![1],
            ..Fake::default()
        };
        let (fake, tab, _events) = started(fake);
        let size = |columns| TermSize { columns, lines: 10 };
        // The user drags the border.
        for columns in [50, 51, 52] {
            tab.fit(size(columns));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(*fake.resized.lock().unwrap(), [size(52)]);
        // The same size again is no news.
        tab.fit(size(52));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(fake.resized.lock().unwrap().len(), 1);
        // The connection fails once: the size is asked again.
        tab.fit(size(60));
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(
            *fake.resized.lock().unwrap(),
            [size(52), size(60), size(60)]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_output_is_followed_until_the_end() {
        let lost = TerminalError::Transport("no link".into());
        let items = vec![TermItem::Output("hi".into()), TermItem::Exited(Some(0))];
        let fake = Fake {
            items: Mutex::new(vec![Err(lost.clone()), Ok(items.clone())]),
            ..Fake::default()
        };
        let (fake, _tab, mut events) = started(fake);
        // Without a connection it is tried again.
        assert_eq!(events.recv().await, Some(Event::Failed(lost)));
        for item in items {
            assert_eq!(events.recv().await, Some(Event::Item(item)));
        }
        assert_eq!(events.recv().await, Some(Event::Ended));
        tokio::time::sleep(Duration::from_secs(10)).await;
        // The end is the end.
        assert_eq!(*fake.subscribed.lock().unwrap(), 2);

        // A terminal that is not there is not asked for again.
        let fake = Fake {
            items: Mutex::new(vec![Err(TerminalError::NotFound)]),
            ..Fake::default()
        };
        let (fake, _tab, mut events) = started(fake);
        let gone = Event::Failed(TerminalError::NotFound);
        assert_eq!(events.recv().await, Some(gone));
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(*fake.subscribed.lock().unwrap(), 1);
    }
}
