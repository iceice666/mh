//! How the window looks: the colours, the sizes and the small parts that the views
//! share. The pictures in `plans/mockups/` are the source.
//!
//! A view takes its colours from [`colors`] and its lengths from [`u`], so that the
//! theme and the text size of the user reach all of it.

mod colors;
mod parts;
pub mod settings;

use gpui::{App, Rems, px, rems};
use gpui_component::{Theme, ThemeRegistry};
pub use gpui_kit_assets::IconName;

pub use self::colors::{Colors, colors};
pub use self::parts::{
    Busy, button, card, card_head, counts, dot, field, icon, icon_button, keys, notice, pill,
    radio, row, segment, segments, short_path, shortcut, small_button, tick,
};

/// The themes of the components: one light, one dark.
const THEMES: &str = include_str!("themes.json");

/// The size of the text in the themes, and of code. The pictures are drawn for them.
const TEXT_SIZE: f32 = 15.0;
const CODE_SIZE: f32 = 12.0;

/// A length of the pictures, in pixels. It grows and shrinks with the text size that
/// the user chose.
pub fn u(px: f32) -> Rems {
    rems(px / TEXT_SIZE)
}

/// Prepares the component library, with the themes of mh. The application calls this
/// once, before its first window.
pub(crate) fn install(cx: &mut App) {
    gpui_component::init(cx);
    let registry = ThemeRegistry::global_mut(cx);
    let read = registry.load_themes_from_str(THEMES);
    read.expect("themes.json has themes");
    let named = |name: &str| registry.themes()[name].clone();
    let (light, dark) = (named("mh Light"), named("mh Dark"));
    let theme = Theme::global_mut(cx);
    (theme.light_theme, theme.dark_theme) = (light, dark);
    // A border with another colour says where the keys go. The ring of the library is
    // thick, and the parts of the window that scroll would cut it.
    theme.focus_ring = false;
    Theme::sync_system_appearance(None, cx);
}

/// Gives the window the text size that the user chose, in pixels. A theme has a text size
/// of its own, so this is needed again after each change of the theme.
pub fn set_text_size(size: Option<f32>, cx: &mut App) {
    let size = size.filter(|size| size.is_finite()).unwrap_or(TEXT_SIZE);
    let size = size.clamp(10.0, 28.0);
    let theme = Theme::global_mut(cx);
    theme.font_size = px(size);
    theme.mono_font_size = px(CODE_SIZE * size / TEXT_SIZE);
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use gpui::{Hsla, TestAppContext};
    use gpui_component::{ActiveTheme as _, ThemeMode};

    use super::*;

    #[gpui::test]
    fn the_components_have_the_colours_of_the_window(cx: &mut TestAppContext) {
        cx.update(install);
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            cx.update(|cx| {
                Theme::change(mode, None, cx);
                let (c, theme) = (colors(cx), cx.theme());
                assert_eq!(theme.font_size.as_f32(), TEXT_SIZE);
                assert_eq!(theme.mono_font_size.as_f32(), CODE_SIZE);
                let same: [(&str, Hsla, Hsla); 9] = [
                    ("background", theme.background, c.ground),
                    ("foreground", theme.foreground, c.text),
                    ("muted_foreground", theme.muted_foreground, c.muted),
                    ("border", theme.border, c.line),
                    ("input", theme.input, c.edge),
                    ("sidebar", theme.sidebar, c.panel),
                    ("status_bar", theme.status_bar, c.panel),
                    ("red", theme.red, c.red),
                    ("green", theme.green, c.green),
                ];
                for (what, of_theme, of_window) in same {
                    let (a, b) = (of_theme.to_rgb(), of_window.to_rgb());
                    assert_eq!(u32::from(a), u32::from(b), "{mode:?}: {what}");
                }
            });
        }
    }
}
