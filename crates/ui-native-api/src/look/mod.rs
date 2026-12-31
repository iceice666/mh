//! How the window looks: the colours, the sizes and the small parts that the views
//! share.
//!
//! A view takes its colours from [`colors`] and its lengths from [`u`], so that the
//! theme and the text size of the user reach all of it.

mod colors;
mod model_menu;
mod native;
mod parts;
pub mod settings;

use gpui::{App, Div, FontWeight, Global, Rems, Styled as _, div, px, rems};
use gpui_component::{Theme, ThemeRegistry};
pub use gpui_kit_assets::IconName;

pub use self::colors::{Colors, colors};
pub use self::model_menu::ModelMenu;
pub use self::native::set_native;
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

struct Typography {
    serif: Option<&'static str>,
    native: bool,
}
impl Global for Typography {}

struct SidebarVisible(bool);
impl Global for SidebarVisible {}

/// Whether navigation fits beside the current workspace. A workspace can show
/// its own page controls when the sidebar is closed or the window is narrow.
pub fn sidebar_visible(cx: &App) -> bool {
    cx.try_global::<SidebarVisible>().is_some_and(|side| side.0)
}

/// Set by the shell once it knows the panes in the current frame.
pub fn set_sidebar_visible(visible: bool, cx: &mut App) {
    if sidebar_visible(cx) != visible {
        cx.set_global(SidebarVisible(visible));
    }
}

/// Whether this application uses the system-style profile.
pub fn is_native(cx: &App) -> bool {
    cx.try_global::<Typography>()
        .is_some_and(|style| style.native)
}

/// The native profile keeps the system font at every level. The desktop profile
/// uses an installed serif face for titles when available.
pub fn headline(size: f32, cx: &App) -> Div {
    let title = div().text_size(u(size)).line_height(u(size * 1.3));
    let style = cx.global::<Typography>();
    match style.serif.filter(|_| !style.native) {
        Some(name) => title.font_family(name).font_weight(FontWeight::NORMAL),
        None => title.font_weight(FontWeight::SEMIBOLD),
    }
}

/// Prepares the component library, with the themes of mh. The application calls this
/// once, before its first window.
pub(crate) fn install(cx: &mut App) {
    gpui_component::init(cx);
    let fonts = cx.text_system().all_font_names();
    let heading = ["Georgia", "Noto Serif", "Liberation Serif", "DejaVu Serif"]
        .into_iter()
        .find(|face| fonts.iter().any(|name| name == face));
    cx.set_global(Typography {
        serif: heading,
        native: false,
    });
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
    use gpui::TestAppContext;
    use gpui_component::{ActiveTheme as _, ThemeMode};

    use super::*;

    #[gpui::test]
    fn the_components_have_the_colours_of_the_window(cx: &mut TestAppContext) {
        cx.update(install);
        for native in [false, true, false] {
            cx.update(|cx| set_native(native, cx));
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                cx.update(|cx| {
                    Theme::change(mode, None, cx);
                    let (c, theme) = (colors(cx), cx.theme());
                    assert_eq!(theme.font_size.as_f32(), TEXT_SIZE);
                    assert_eq!(theme.mono_font_size.as_f32(), CODE_SIZE);
                    let same = [
                        ("primary", theme.primary, c.accent),
                        ("primary foreground", theme.primary_foreground, c.ground),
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
}
