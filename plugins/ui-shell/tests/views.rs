//! Views that come and go while the window is open.

use std::sync::{Arc, Weak};

use contract_session::SessionId;
use contract_ui::{Action, Contribution, ContributionId, Slot, UiError, UiFeed, UiShell};
use futures_util::stream::{self, BoxStream, StreamExt as _};
use gpui::{
    Context as ViewContext, InteractiveElement as _, IntoElement, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use mh_core::{Context, Manifest, Plugin, PluginState, Runtime, async_trait};
use tokio::sync::mpsc;
use ui_native_api::testing::Screen;
use ui_native_api::{ViewFactory, ViewHost, ViewInfo};
use ui_shell::UiShellPlugin;

struct NoFeed;

#[async_trait]
impl UiFeed for NoFeed {
    async fn subscribe(&self) -> Result<BoxStream<'static, Vec<Contribution>>, UiError> {
        Ok(stream::pending().boxed())
    }

    async fn invoke(&self, _: ContributionId, _: Action) -> Result<Option<String>, UiError> {
        Err(UiError::NotFound)
    }
}

struct Feed;

#[async_trait]
impl Plugin for Feed {
    fn manifest(&self) -> Manifest {
        Manifest::new("feed").provides::<dyn UiFeed>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        ctx.provide::<dyn UiFeed>(Arc::new(NoFeed))?;
        Ok(())
    }
}

/// What the view holds.
struct Text(&'static str);

struct Label(Arc<Text>);

impl Render for Label {
    fn render(&mut self, _: &mut Window, _: &mut ViewContext<Self>) -> impl IntoElement {
        let text = div().id("label").role(Role::Status).size_full();
        text.aria_label(self.0.0)
    }
}

/// Puts its own name in a slot.
struct Adds(&'static str, Slot);

#[async_trait]
impl Plugin for Adds {
    fn manifest(&self) -> Manifest {
        Manifest::new(self.0).requires::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let held = Arc::new(Text(self.0));
        let watch: Weak<_> = Arc::downgrade(&held);
        // It runs after the view was removed.
        ctx.effect(async move {
            assert_eq!(watch.strong_count(), 0, "the view is still there");
        })?;
        let view = ViewFactory::new(move |_, _| Label(held));
        let info = ViewInfo::new(self.0, self.0);
        ctx.require::<dyn ViewHost>()?
            .add_view(&ctx, self.1, info, view)?;
        Ok(())
    }
}

/// Puts a session on the screen: the start of a new one has not all the slots.
struct Opens;

#[async_trait]
impl Plugin for Opens {
    fn manifest(&self) -> Manifest {
        Manifest::new("opens").requires::<dyn UiShell>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let session = Some(SessionId::new("s"));
        ctx.require::<dyn UiShell>()?.show_session(session);
        Ok(())
    }
}

#[test]
fn views_come_and_go_in_each_slot() {
    let mut screen = Screen::new();
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let wait = |screen: &mut Screen, work: futures_util::future::BoxFuture<'static, ()>| {
        let work = tokio.spawn(work);
        screen.until("end of the work", |_| work.is_finished());
        tokio.block_on(work).unwrap();
    };
    let slots = [
        ("title", Slot::Titlebar),
        ("left", Slot::SidebarLeft),
        ("tabs", Slot::WorkspaceTabs),
        ("right", Slot::SidebarRight),
        ("bottom", Slot::PanelBottom),
        ("bar", Slot::Statusbar),
    ];
    let runtime = Runtime::new();
    let (closed, _is_closed) = mpsc::unbounded_channel();
    runtime.add(Arc::new(Feed)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let shell = UiShellPlugin::new(screen.ui.clone(), closed, dir.path(), dir.path());
    runtime.add(Arc::new(shell)).unwrap();
    runtime.add(Arc::new(Opens)).unwrap();
    for (name, slot) in slots {
        runtime.add(Arc::new(Adds(name, slot))).unwrap();
    }
    let of = runtime.clone();
    wait(
        &mut screen,
        Box::pin(async move { of.start().await.unwrap() }),
    );
    let shown = |screen: &mut Screen| {
        let text = screen.text();
        let is_there = |(name, _): &(&'static str, Slot)| text.iter().any(|t| t == name);
        let all: Vec<_> = slots.iter().filter(|slot| is_there(slot)).collect();
        all.iter().map(|(name, _)| *name).collect::<Vec<_>>()
    };
    let all: Vec<_> = slots.iter().map(|(name, _)| *name).collect();
    // The panel at the bottom has a view, so it has a switch. It starts closed.
    screen.click("Show the bottom panel");
    screen.shows("Hide the bottom panel");
    assert_eq!(shown(&mut screen), all);
    for (name, _) in slots {
        let of = runtime.clone();
        wait(
            &mut screen,
            Box::pin(async move { of.disable(name).await.unwrap() }),
        );
        // A leak or an error of the effect would be another state.
        let state = runtime.status().into_iter().find(|p| p.name == name);
        assert_eq!(state.unwrap().state, PluginState::Disabled, "{name}");
        let rest: Vec<_> = all.iter().copied().filter(|n| *n != name).collect();
        assert_eq!(shown(&mut screen), rest);
        let of = runtime.clone();
        wait(
            &mut screen,
            Box::pin(async move { of.enable(name).await.unwrap() }),
        );
        assert_eq!(shown(&mut screen), all);
    }
    let of = runtime.clone();
    wait(&mut screen, Box::pin(async move { of.shutdown().await }));
    assert_eq!(screen.windows(), 0);
}
