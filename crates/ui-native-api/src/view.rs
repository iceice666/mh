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
        view: ViewFactory,
    ) -> mh_core::Result<ContributionId>;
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
