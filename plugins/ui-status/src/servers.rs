//! The settings page with the servers that the client knows: the user adds one,
//! removes one, or makes the window show another one.

use std::sync::Arc;

use contract_remote::{Connection, ConnectionName, Connections};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _, Task, Window,
    div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use ui_native_api::on_runtime;

/// The name of the page, for `reveal`.
pub const PAGE: &str = "settings.connections";

pub struct Servers {
    plugin: mh_core::Context,
    servers: Arc<dyn Connections>,
    current: ConnectionName,
    name: Entity<InputState>,
    url: Entity<InputState>,
    token: Entity<InputState>,
    error: Option<String>,
    /// The server that the user is asked about once more.
    removing: Option<ConnectionName>,
    _current: Task<()>,
}

impl Servers {
    pub fn new(
        plugin: mh_core::Context,
        servers: Arc<dyn Connections>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field =
            |hint: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let (name, url) = (field("office"), field("ws://host:7400"));
        let token = field("office.token");
        let mut now = servers.current();
        let current = now.borrow_and_update().clone();
        let follow = cx.spawn(async move |page, cx| {
            while now.changed().await.is_ok() {
                let name = now.borrow_and_update().clone();
                let set = page.update(cx, |page: &mut Self, cx| {
                    page.current = name;
                    cx.notify();
                });
                if set.is_err() {
                    return;
                }
            }
        });
        Self {
            plugin,
            servers,
            current,
            name,
            url,
            token,
            error: None,
            removing: None,
            _current: follow,
        }
    }

    fn failed(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.error = error;
        cx.notify();
    }

    fn switch(&mut self, name: ConnectionName, cx: &mut Context<Self>) {
        let servers = self.servers.clone();
        let switched = on_runtime(&self.plugin, async move { servers.switch(name).await });
        cx.spawn(async move |page, cx| {
            if let Ok(result) = switched.await {
                let error = result.err().map(|error| error.to_string());
                let _ = page.update(cx, |page: &mut Self, cx| page.failed(error, cx));
            }
        })
        .detach();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = |field: &Entity<InputState>| field.read(cx).value().trim().to_string();
        let connection = Connection {
            name: ConnectionName::new(text(&self.name)),
            url: text(&self.url),
            token_file: text(&self.token).into(),
        };
        // It writes a small file. The page waits for it, so that the list is right.
        match self.servers.add(connection) {
            Ok(()) => {
                for field in [&self.name, &self.url, &self.token] {
                    field.update(cx, |field, cx| field.set_value("", window, cx));
                }
                self.failed(None, cx);
            }
            Err(error) => self.failed(Some(error.to_string()), cx),
        }
    }

    fn remove(&mut self, name: &ConnectionName, cx: &mut Context<Self>) {
        self.removing = None;
        let removed = self.servers.remove(name);
        self.failed(removed.err().map(|error| error.to_string()), cx);
    }

    fn row(&self, at: usize, server: &Connection, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let name = server.name.clone();
        let is_current = name == self.current;
        let line = h_flex()
            .id(("server", at))
            .role(Role::Group)
            .aria_label(match is_current {
                true => format!("Server {name}, in use"),
                false => format!("Server {name}"),
            })
            .w_full()
            .gap_3()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(name.to_string()))
                    .child(div().truncate().text_sm().text_color(muted).child(format!(
                        "{}, token in {}",
                        server.url,
                        server.token_file.display()
                    ))),
            );
        if self.removing.as_ref() == Some(&name) {
            let gone = name.clone();
            let remove = cx.listener(move |page: &mut Self, _, _, cx| page.remove(&gone, cx));
            let keep = cx.listener(|page: &mut Self, _, _, cx| {
                page.removing = None;
                cx.notify();
            });
            let yes = Button::new(("remove-for-good", at))
                .label("Remove")
                .danger()
                .small();
            let yes = yes.accessibility_label(format!("Remove {name} for good"));
            let no = Button::new(("keep", at)).label("Keep").ghost().small();
            let no = no.accessibility_label(format!("Keep {name}"));
            return line
                .child(yes.on_click(remove))
                .child(no.on_click(keep))
                .into_any_element();
        }
        if is_current {
            let label = div().text_sm().text_color(muted).child("In use");
            return line.child(label).into_any_element();
        }
        let to = name.clone();
        let switch = cx.listener(move |page: &mut Self, _, _, cx| page.switch(to.clone(), cx));
        let button = Button::new(("switch", at))
            .label("Switch")
            .outline()
            .small();
        let button = button.accessibility_label(format!("Switch to {name}"));
        let line = line.child(button.on_click(switch));
        // The server of the profile is not in the list that the user can change.
        if name.is_default() {
            return line.into_any_element();
        }
        let asked = name.clone();
        let ask = cx.listener(move |page: &mut Self, _, _, cx| {
            page.removing = Some(asked.clone());
            cx.notify();
        });
        let remove = Button::new(("remove", at)).label("Remove").ghost().small();
        let remove = remove.accessibility_label(format!("Remove {name}"));
        line.child(remove.on_click(ask)).into_any_element()
    }
}

impl Render for Servers {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let servers = self.servers.list();
        let rows: Vec<AnyElement> = servers
            .iter()
            .enumerate()
            .map(|(at, server)| self.row(at, server, cx))
            .collect();
        let error = self.error.clone().map(|error| {
            let line = div()
                .id("error")
                .role(Role::Alert)
                .aria_label(error.clone());
            line.text_color(cx.theme().danger).child(error)
        });
        let heading = |text: &'static str| {
            div()
                .pt_2()
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(text)
        };
        let about = |text: &'static str| div().text_sm().text_color(muted).child(text);
        let add = cx.listener(|page: &mut Self, _, window, cx| page.add(window, cx));
        let add = Button::new("add")
            .label("Add server")
            .primary()
            .small()
            .on_click(add);
        v_flex()
            .id("connections")
            .role(Role::Group)
            .aria_label("Connections")
            .w_full()
            .max_w(px(720.))
            .gap_3()
            .p_6()
            .child(div().text_xl().child("Connections"))
            .child(about(
                "The window shows the sessions of one server at a time. A turn on another \
                 server goes on there, and is whole when you come back.",
            ))
            .children(error)
            .children(rows)
            .child(heading("Another server"))
            .child(about(
                "The token of a server is in the file `token` in its config directory. Copy \
                 that file to this machine, and name it here. A name without a directory is a \
                 file in the config directory of mh.",
            ))
            .child(
                Input::new(&self.name)
                    .small()
                    .aria_label("Name of the server"),
            )
            .child(
                Input::new(&self.url)
                    .small()
                    .aria_label("Address of the server"),
            )
            .child(
                Input::new(&self.token)
                    .small()
                    .aria_label("File with the token"),
            )
            .child(h_flex().child(add))
    }
}
