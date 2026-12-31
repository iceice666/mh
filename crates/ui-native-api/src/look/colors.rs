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
    ground: 0xfffefa, 0x192427;
    /// Behind a sidebar, the status bar and the head of a card.
    panel: 0xf3f5f0, 0x202d30;

    text: 0x202f31, 0xe4ede9;
    /// The text of a filter that is not chosen, and the output of a command.
    soft: 0x364b49, 0xc8d7d3;
    /// Text of second rank: a description, a tab that is not in front.
    second: 0x4e605e, 0xb2c5c1;
    /// Text of third rank: a time, a path next to a name.
    muted: 0x526561, 0xa2b7b3;
    /// Not for text that the user has to read: a separator, an arrow.
    faint: 0x889d96, 0x708582;

    /// Between two parts of the window, and around a card.
    line: 0xe1e7df, 0x304042;
    /// Around a control.
    edge: 0xcdd8d1, 0x415356;
    /// Around the input of the conversation.
    heavy_edge: 0xb5c6bd, 0x52696b;

    /// A row of a sidebar under the pointer.
    hover: 0xe8eee7, 0x28393c;
    /// The row of a sidebar that the window shows.
    picked: 0xd9eee6, 0x314946;
    /// The tab in front.
    tab: 0xe4efe9, 0x304441;
    /// Behind a switch with several parts.
    track: 0xeaeee8, 0x263538;
    /// The part of it that is chosen.
    knob: 0xfffefa, 0x3b5150;
    /// A text field without a border.
    field: 0xe8eee8, 0x28393c;
    /// A message of the user.
    bubble: 0xeef4ef, 0x223436;
    /// Code inside of a sentence.
    code: 0xedf1eb, 0x2a3b3d;

    /// Primary controls and navigation.
    accent: 0x105747, 0x99e6c7;
    green: 0x146340, 0x92dfb6;
    red: 0xa53436, 0xff9892;
    red_edge: 0xf0b8af, 0x79494a;
    red_ground: 0xfff2ed, 0x3a272b;
    /// Something waits for the user.
    amber: 0xbf7521, 0xf2be71;
    amber_text: 0x874912, 0xffd294;
    amber_ground: 0xfff3db, 0x382f22;
    /// The agent works, or it asks something.
    blue: 0x27679e, 0x81bbe9;
    blue_text: 0x205780, 0xa5d3f5;
    blue_ground: 0xeef6fd, 0x203345;

    /// Behind a line that was added.
    added: 0xe2f5e8, 0x193f34;
    /// Behind a line that was removed.
    removed: 0xfce9e6, 0x442f34;
}

/// The colours of the theme that the window has now.
pub fn colors(cx: &App) -> Colors {
    if super::is_native(cx) {
        return super::native::current(cx, cx.theme().mode.is_dark());
    }
    match cx.theme().mode.is_dark() {
        true => *DARK,
        false => *LIGHT,
    }
}

/// The contrast of WCAG. A text needs 4.5.
pub(super) fn contrast(a: Hsla, b: Hsla) -> f32 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_text_can_be_read() {
        for (theme, c) in [
            ("light", *LIGHT),
            ("dark", *DARK),
            ("native light", *super::super::native::LIGHT),
            ("native dark", *super::super::native::DARK),
        ] {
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
                ("primary", c.accent, c.ground),
                ("primary on selected row", c.accent, c.picked),
                ("primary on a switch", c.accent, c.knob),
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
