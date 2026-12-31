use std::sync::LazyLock;

use gpui::{App, Hsla, rgb};
use gpui_component::ActiveTheme as _;

/// Each colour has two values: one for the light theme, one for the dark one.
macro_rules! colors {
    ($($(#[$about:meta])* $name:ident: $light:literal, $dark:literal;)*) => {
        /// The colours of the parts that mh draws itself. The components of the library
        /// have theirs from `themes.json`.
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct Colors {
            $($(#[$about])* pub $name: Hsla,)*
        }

        static LIGHT: LazyLock<Colors> = LazyLock::new(|| Colors {
            $($name: rgb($light).into(),)*
        });

        static DARK: LazyLock<Colors> = LazyLock::new(|| Colors {
            $($name: rgb($dark).into(),)*
        });
    };
}

colors! {
    /// Behind the conversation and behind a control.
    ground: 0xffffff, 0x121212;
    /// Behind a sidebar, the status bar and the head of a card.
    panel: 0xfafafa, 0x171717;

    text: 0x0a0a0a, 0xededed;
    /// The text of a filter that is not chosen, and the output of a command.
    soft: 0x404040, 0xcfcfcf;
    /// Text of second rank: a description, a tab that is not in front.
    second: 0x525252, 0xb5b5b5;
    /// Text of third rank: a time, a path next to a name.
    muted: 0x666666, 0x9a9a9a;
    /// Not for text that the user has to read: a separator, an arrow.
    faint: 0xa3a3a3, 0x6b6b6b;

    /// Between two parts of the window, and around a card.
    line: 0xe5e5e5, 0x2a2a2a;
    /// Around a control.
    edge: 0xd4d4d4, 0x3a3a3a;
    /// Around the input of the conversation.
    heavy_edge: 0xc4c4c4, 0x4a4a4a;

    /// A row of a sidebar under the pointer.
    hover: 0xf0f0f0, 0x212121;
    /// The row of a sidebar that the window shows.
    picked: 0xe5e5e5, 0x2b2b2b;
    /// The tab in front.
    tab: 0xf0f0f0, 0x262626;
    /// Behind a switch with several parts.
    track: 0xededed, 0x232323;
    /// The part of it that is chosen.
    knob: 0xffffff, 0x3d3d3d;
    /// A text field without a border.
    field: 0xefefef, 0x212121;
    /// A message of the user.
    bubble: 0xf5f5f5, 0x212121;
    /// Code inside of a sentence.
    code: 0xf0f0f0, 0x282828;

    green: 0x166534, 0x4ade80;
    red: 0xb91c1c, 0xf87171;
    red_edge: 0xf0b4b4, 0x6b2626;
    red_ground: 0xfef5f5, 0x241313;
    /// Something waits for the user.
    amber: 0xd97706, 0xd98a0b;
    amber_text: 0x92400e, 0xfbbf24;
    amber_ground: 0xfffbeb, 0x221a0a;
    /// The agent works, or it asks something.
    blue: 0x2563eb, 0x3b82f6;
    blue_text: 0x1d4ed8, 0x93c5fd;
    blue_ground: 0xf5f8ff, 0x111a2b;

    /// Behind a line that was added.
    added: 0xe8f7ed, 0x13291b;
    /// Behind a line that was removed.
    removed: 0xfdecec, 0x321a1a;
}

/// The colours of the theme that the window has now.
pub fn colors(cx: &App) -> Colors {
    match cx.theme().mode.is_dark() {
        true => *DARK,
        false => *LIGHT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contrast of WCAG. A text needs 4.5.
    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let light = |color: Hsla| {
            let color = color.to_rgb();
            let part = |value: f32| match value <= 0.04045 {
                true => value / 12.92,
                false => ((value + 0.055) / 1.055).powf(2.4),
            };
            0.2126 * part(color.r) + 0.7152 * part(color.g) + 0.0722 * part(color.b)
        };
        let (a, b) = (light(a) + 0.05, light(b) + 0.05);
        a.max(b) / a.min(b)
    }

    #[test]
    fn every_text_can_be_read() {
        for (theme, c) in [("light", *LIGHT), ("dark", *DARK)] {
            let texts = [
                ("text", c.text),
                ("soft", c.soft),
                ("second", c.second),
                ("muted", c.muted),
            ];
            let grounds = [
                ("ground", c.ground),
                ("panel", c.panel),
                ("hover", c.hover),
                ("picked", c.picked),
                ("tab", c.tab),
                ("track", c.track),
                ("field", c.field),
                ("bubble", c.bubble),
            ];
            for (text, color) in texts {
                for (ground, behind) in grounds {
                    let contrast = contrast(color, behind);
                    let what = format!("{theme}: {text} on {ground} has {contrast:.2}");
                    assert!(contrast >= 4.5, "{what}");
                }
            }
            let pairs = [
                ("green", c.green, c.ground),
                ("green on a picked row", c.green, c.picked),
                ("red", c.red, c.ground),
                ("red on its own ground", c.red, c.red_ground),
                ("red on a picked row", c.red, c.picked),
                ("amber", c.amber_text, c.amber_ground),
                ("amber on a picked row", c.amber_text, c.picked),
                ("blue", c.blue_text, c.blue_ground),
                ("an added line", c.text, c.added),
                ("a removed line", c.text, c.removed),
            ];
            for (what, text, ground) in pairs {
                let contrast = contrast(text, ground);
                assert!(contrast >= 4.5, "{theme}: {what} has {contrast:.2}");
            }
        }
    }
}
