use contract_ui::{ContributionId, Slot};
use gpui::{AnyView, App, AppContext as _, Context, Render, Window};
use tokio::sync::oneshot;

/// The places in the window for views. `ui-shell` provides it. The other contracts are
/// in `contracts/`, but this one has types of gpui.
pub trait ViewHost: Send + Sync {
    /// The view is removed when the scope of `ctx` ends. The scope waits until the view
    /// and everything that it holds are dropped.
    fn add_view(
        &self,
        ctx: &mh_core::Context,
        slot: Slot,
        info: ViewInfo,
        view: ViewFactory,
    ) -> mh_core::Result<ContributionId>;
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
}

impl ViewInfo {
    pub fn new(name: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            title: title.into(),
            group: None,
        }
    }

    pub fn in_group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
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
