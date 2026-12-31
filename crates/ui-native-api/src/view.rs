use contract_ui::{ContributionId, Slot};
use gpui::{AnyView, App, AppContext as _, Context, Render, Window};
use tokio::sync::oneshot;

/// The places in the window for views. `ui-shell` provides it. The other contracts are
/// in `contracts/`, but this one has types of gpui.
pub trait ViewHost: Send + Sync {
    /// The front workspace view. Re-selecting it also asks it to take focus.
    fn workspace(&self) -> tokio::sync::watch::Receiver<String>;

    /// The view is removed when the scope of `ctx` ends. The scope waits until the view
    /// and everything that it holds are dropped.
    fn add_view(
        &self,
        ctx: &mh_core::Context,
        slot: Slot,
        info: ViewInfo,
        view: ViewFactory,
    ) -> mh_core::Result<ContributionId>;

    /// Says how much is in the view with this name, next to its title. It works from any
    /// thread. The view does not have to be on the screen.
    fn set_badge(&self, name: &str, badge: Badge);
}

/// What stands next to the title of a view, on its tab and on its switch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Badge {
    /// How many things of the view the user can look at. Nothing is shown for 0.
    pub count: usize,
    /// How many lines were added and removed.
    pub lines: Option<(usize, usize)>,
}

/// What the window says about a view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewInfo {
    /// A name that stays the same, like `review`. Other plugins bring the view to the
    /// front with it.
    pub name: String,
    /// The text on its tab, and in the list of the settings pages.
    pub title: String,
    /// Only for the slot of the settings: the heading that the page is listed under.
    pub group: Option<String>,
    /// Only for the title bar and the status bar: the view stands at the right end.
    pub at_end: bool,
}

impl ViewInfo {
    pub fn new(name: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            title: title.into(),
            group: None,
            at_end: false,
        }
    }

    pub fn in_group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    pub fn at_end(mut self) -> Self {
        self.at_end = true;
        self
    }
}

type Build = dyn FnOnce(oneshot::Sender<()>, &mut Window, &mut App) -> AnyView + Send;

/// Makes a view on the main thread.
pub struct ViewFactory(Box<Build>);

impl ViewFactory {
    pub fn new<V: Render>(
        build: impl FnOnce(&mut Window, &mut Context<V>) -> V + Send + 'static,
    ) -> Self {
        Self(Box::new(move |released, window, cx| {
            let view = cx.new(|cx| build(window, cx));
            cx.observe_release(&view, move |_, _| {
                let _ = released.send(());
            })
            .detach();
            view.into()
        }))
    }

    /// `released` gets a message, or is dropped, when nobody has the view any more. The
    /// main thread drops the view before it runs the next job.
    pub fn build(
        self,
        released: oneshot::Sender<()>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyView {
        (self.0)(released, window, cx)
    }
}
