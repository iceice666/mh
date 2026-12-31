//! The machine that a new session works on. The client of several servers can go to
//! another one here, like in the list of the sessions: the whole window goes there.

use std::sync::Arc;

use contract_remote::Connections;
use contract_ui::UiShell;
use gpui::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, div,
};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use mh_core::Context as Plugin;
use ui_native_api::look::{IconName, icon, u};
use ui_native_api::on_runtime;

use crate::directory::{chip, fact};

#[derive(Clone)]
pub struct Machine {
    pub plugin: Plugin,
    pub shell: Arc<dyn UiShell>,
    /// `None` when the agent is in this process.
    pub servers: Option<Arc<dyn Connections>>,
}

impl Machine {
    pub fn chip(&self, cx: &App) -> AnyElement {
        let name = self.shell.machine();
        let Some(servers) = self.servers.clone() else {
            return fact(IconName::Monitor, name.clone(), cx)
                .id("machine")
                .role(Role::Label)
                .aria_label(format!("On {name}"))
                .into_any_element();
        };
        let shown = div()
            .id("chosen-machine")
            .role(Role::Label)
            .aria_label(name.clone())
            .max_w(u(200.))
            .truncate()
            .child(name.clone());
        let of = self.clone();
        let (sign, arrow) = (icon(IconName::Server, 13.), Some(IconName::ChevronDown));
        chip("machine", sign, shown, arrow, cx)
            .accessibility_label("Choose the machine")
            .dropdown_menu(move |mut menu, _, _| {
                for server in servers.list() {
                    let (of, to, servers) = (of.clone(), server.name, servers.clone());
                    let item = PopupMenuItem::new(to.to_string()).checked(to.0 == name);
                    menu = menu.item(item.on_click(move |_, _, _| {
                        let (servers, to, shell) = (servers.clone(), to.clone(), of.shell.clone());
                        drop(on_runtime(&of.plugin, async move {
                            if let Err(error) = servers.switch(to).await {
                                shell.notify(error.to_string());
                            }
                        }));
                    }));
                }
                menu
            })
            .into_any_element()
    }
}
