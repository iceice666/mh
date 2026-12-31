//! The settings page with the servers that the client knows: the user adds one,
//! removes one, or makes the window show another one.

use std::sync::Arc;

use contract_remote::{Connection, ConnectionName, Connections};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Task, Window, div,
};
use gpui_component::ActiveTheme as _;
use gpui_component::button::ButtonVariants as _;
use gpui_component::input::InputState;
use ui_native_api::look::{button, colors, field, settings, u};
use ui_native_api::{Badge, ViewHost, on_runtime};

/// The name of the page, for `reveal`.
pub const PAGE: &str = "settings.connections";

pub struct Servers {
    plugin: mh_core::Context,
    servers: Arc<dyn Connections>,
    views: Arc<dyn ViewHost>,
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
        views: Arc<dyn ViewHost>,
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
        let page = Self {
            plugin,
            servers,
            views,
            current,
            name,
            url,
            token,
            error: None,
            removing: None,
            _current: follow,
        };
        page.count();
        page
    }

    /// Says next to the title of the page how many servers there are.
    fn count(&self) {
        let badge = Badge {
            count: self.servers.list().len(),
            lines: None,
        };
        self.views.set_badge(PAGE, badge);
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
                self.count();
                self.failed(None, cx);
            }
            Err(error) => self.failed(Some(error.to_string()), cx),
        }
    }

    fn remove(&mut self, name: &ConnectionName, cx: &mut Context<Self>) {
        self.removing = None;
        let removed = self.servers.remove(name);
        self.count();
        self.failed(removed.err().map(|error| error.to_string()), cx);
    }

    fn row(&self, at: usize, server: &Connection, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let name = server.name.clone();
        let is_current = name == self.current;
        let about = div().truncate().child(format!(
            "{} \u{b7} token in {}",
            server.url,
            server.token_file.display()
        ));
        let controls = if self.removing.as_ref() == Some(&name) {
            let gone = name.clone();
            let remove = cx.listener(move |page: &mut Self, _, _, cx| page.remove(&gone, cx));
            let keep = cx.listener(|page: &mut Self, _, _, cx| {
                page.removing = None;
                cx.notify();
            });
            let yes = button(("remove-for-good", at), "Remove").danger();
            let yes = yes.accessibility_label(format!("Remove {name} for good"));
            let no = button(("keep", at), "Keep").accessibility_label(format!("Keep {name}"));
            vec![yes.on_click(remove), no.on_click(keep)]
        } else if is_current {
            Vec::new()
        } else {
            let to = name.clone();
            let switch = cx.listener(move |page: &mut Self, _, _, cx| page.switch(to.clone(), cx));
            let switch = button(("switch", at), "Switch").on_click(switch);
            let mut all = vec![switch.accessibility_label(format!("Switch to {name}"))];
            // The server of the profile is not in the list that the user can change.
            if !name.is_default() {
                let asked = name.clone();
                let ask = cx.listener(move |page: &mut Self, _, _, cx| {
                    page.removing = Some(asked.clone());
                    cx.notify();
                });
                let remove = button(("remove", at), "Remove").on_click(ask);
                all.push(remove.accessibility_label(format!("Remove {name}")));
            }
            all
        };
        let in_use = is_current.then(|| {
            let line = div().text_size(u(12.)).text_color(c.second);
            line.child("In use")
        });
        let control = gpui_component::h_flex().gap(u(8.));
        let control = control.children(in_use).children(controls);
        settings::row(SharedString::from(name.to_string()), about, control, cx)
            .id(("server", at))
            .role(Role::Group)
            .aria_label(match is_current {
                true => format!("Server {name}, in use"),
                false => format!("Server {name}"),
            })
            .into_any_element()
    }

    /// A field of the form for another server.
    fn input(
        &self,
        text: &Entity<InputState>,
        title: &'static str,
        label: &'static str,
        about: &'static str,
        cx: &Context<Self>,
    ) -> AnyElement {
        let input = field(text, 28.).aria_label(label);
        let input = input.font_family(cx.theme().mono_font_family.clone());
        let place = div().w(u(300.)).child(input.text_size(u(12.)));
        settings::row(title, about, place, cx).into_any_element()
    }
}

impl Render for Servers {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            line.text_color(colors(cx).red).child(error)
        });
        let fields = [
            self.input(
                &self.name,
                "Name",
                "Name of the server",
                "The window lists the server with it.",
                cx,
            ),
            self.input(
                &self.url,
                "Address",
                "Address of the server",
                "It begins with ws:// or wss://.",
                cx,
            ),
            self.input(
                &self.token,
                "Token file",
                "File with the token",
                "A name without a directory is a file in the config directory of mh.",
                cx,
            ),
        ];
        let add = cx.listener(|page: &mut Self, _, window, cx| page.add(window, cx));
        let add = button("add", "Add server").primary().on_click(add);
        let about = div().text_color(colors(cx).second).child(
            "The token of a server is in the file \u{201c}token\u{201d} in its config directory. \
             Copy that file to this machine, and name it here.",
        );
        settings::page(
            "Connections",
            "The window shows the sessions of one server at a time. A turn on another server \
             goes on there, and is whole when you come back.",
            "",
            cx,
        )
        .children(error)
        .child(settings::section("Servers", None).child(settings::rows(rows, cx)))
        .child(
            settings::section("Another server", None)
                .child(about)
                .child(settings::rows(fields, cx))
                .child(gpui_component::h_flex().child(add)),
        )
    }
}
