//! Where the parts of the window are, and how large. It is kept in `window.json`.

use std::collections::BTreeMap;

use contract_ui::Slot;
use serde::{Deserialize, Serialize};

/// The smallest and the largest size of a side or of the panel, in pixels.
pub const MIN: f32 = 200.0;
pub const MAX: f32 = 640.0;
/// What the conversation needs at least. A window that is narrower hides the sides.
const MIN_CENTER: f32 = 360.0;

/// The key of this plugin in `window.json`.
pub const KEY: &str = "shell";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub left: Pane,
    pub right: Pane,
    pub bottom: Pane,
    /// The view in front of a slot with tabs, by the names of both.
    pub tabs: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pane {
    pub open: bool,
    pub size: f32,
}

impl Default for Layout {
    fn default() -> Self {
        let pane = |size| Pane { open: true, size };
        // The panel is closed until the user wants a terminal: it takes its height
        // from the conversation.
        let bottom = Pane {
            open: false,
            size: 280.0,
        };
        Self {
            left: pane(264.0),
            right: pane(440.0),
            bottom,
            tabs: BTreeMap::new(),
        }
    }
}

impl Pane {
    /// The size, also when the file has nonsense.
    pub fn size(&self) -> f32 {
        match self.size.is_finite() {
            true => self.size.clamp(MIN, MAX),
            false => MIN,
        }
    }
}

/// The order of the tabs. Other views come after these, sorted by their plugin.
pub const TABS: [&str; 3] = ["review", "files", "tasks"];

/// The views that also have a switch in the title bar, in this order.
pub const SWITCHES: [&str; 3] = ["review", "terminal", "files"];

/// The slots that the user can close.
pub const PANES: [Slot; 3] = [Slot::SidebarLeft, Slot::SidebarRight, Slot::PanelBottom];

/// The name of a slot in the file, in the names of the commands and for the user.
pub fn name(slot: Slot) -> &'static str {
    match slot {
        Slot::Titlebar => "titlebar",
        Slot::SidebarLeft => "left",
        Slot::WorkspaceTabs => "workspace",
        Slot::SidebarRight => "right",
        Slot::PanelBottom => "bottom",
        Slot::Statusbar => "statusbar",
        Slot::Settings => "settings",
    }
}

/// What a button and a command call the slot.
pub fn title(slot: Slot) -> &'static str {
    match slot {
        Slot::SidebarLeft => "left sidebar",
        Slot::SidebarRight => "right sidebar",
        Slot::PanelBottom => "bottom panel",
        other => name(other),
    }
}

impl Layout {
    /// Keep explicit pane choices, and start with the workspace clear for the inbox.
    pub fn initial(native: bool, saved: Option<Self>) -> Self {
        let mut layout = saved.unwrap_or_else(|| {
            let mut layout = Self::default();
            if native {
                layout.right.open = false;
            }
            layout
        });
        // The session is restored separately. The workspace follows that session.
        if native {
            layout.tabs.remove(name(Slot::WorkspaceTabs));
        }
        layout
    }

    pub fn pane(&self, slot: Slot) -> Option<&Pane> {
        match slot {
            Slot::SidebarLeft => Some(&self.left),
            Slot::SidebarRight => Some(&self.right),
            Slot::PanelBottom => Some(&self.bottom),
            _ => None,
        }
    }

    pub fn pane_mut(&mut self, slot: Slot) -> Option<&mut Pane> {
        match slot {
            Slot::SidebarLeft => Some(&mut self.left),
            Slot::SidebarRight => Some(&mut self.right),
            Slot::PanelBottom => Some(&mut self.bottom),
            _ => None,
        }
    }

    /// Which of the two sides a window of this width shows. `left` and `right` say
    /// whether the user wants them and they have a view. The right one goes first.
    pub fn sides(&self, width: f32, left: bool, right: bool) -> (bool, bool) {
        let needs = |side: bool, pane: &Pane| match side {
            true => pane.size(),
            false => 0.0,
        };
        let left_needs = needs(left, &self.left);
        let right = right && width >= left_needs + MIN_CENTER + self.right.size();
        let left = left && width >= left_needs + MIN_CENTER;
        (left, right)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_native_workspace_starts_on_its_own_and_respects_saved_panes() {
        let mut layout = Layout::initial(true, None);
        assert!(!layout.right.open);
        layout.right.open = true;
        layout.tabs.insert("workspace".into(), "chat".into());
        layout.tabs.insert("right".into(), "files".into());
        let saved = Layout::initial(true, Some(layout));
        assert!(saved.right.open);
        assert_eq!(saved.tabs["right"], "files");
        assert!(!saved.tabs.contains_key("workspace"));
        assert_eq!(Layout::initial(false, None), Layout::default());
    }

    #[test]
    fn a_narrow_window_hides_the_right_side_first() {
        let layout = Layout::default();
        assert_eq!(layout.sides(1400.0, true, true), (true, true));
        // 264 + 360 + 440 fit no more.
        assert_eq!(layout.sides(1063.0, true, true), (true, false));
        assert_eq!(layout.sides(623.0, true, true), (false, false));
        // Without the left one, the right one has more room.
        assert_eq!(layout.sides(800.0, false, true), (false, true));
        assert_eq!(layout.sides(1400.0, false, false), (false, false));
    }

    #[test]
    fn an_old_or_a_broken_file_still_gives_a_layout() {
        let file = json!({"left": {"open": false, "size": 9e9}});
        let part: Layout = serde_json::from_value(file).unwrap();
        assert!(!part.left.open && part.right.open);
        assert_eq!(part.left.size(), MAX);
        let nan = Pane {
            open: true,
            size: f32::NAN,
        };
        assert_eq!(nan.size(), MIN);
    }
}
