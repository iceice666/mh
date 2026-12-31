//! The system-style window. The traditional themes stay in the registry so a
//! later window in the same app can use the user's original profile again.

use std::sync::LazyLock;

use gpui::{App, Global, Hsla, rgb};
use gpui_component::{Theme, ThemeRegistry};

use super::Colors;

// Use one palette for the shared views and the component library. The accent
// shades are chosen for readable text on both plain and selected rows.
fn palette(dark: bool) -> Colors {
    let pair = |light, night| rgb(if dark { night } else { light }).into();
    Colors {
        ground: pair(0xffffff, 0x1e1e20),
        panel: pair(0xf3f3f5, 0x28282b),
        text: pair(0x1c1c1e, 0xf5f5f7),
        soft: pair(0x36363b, 0xdddddf),
        second: pair(0x4d4d53, 0xc9c9ce),
        muted: pair(0x595961, 0xb5b5bd),
        faint: pair(0x8e8e93, 0x82828b),
        line: pair(0xe4e4e8, 0x39393e),
        edge: pair(0xd1d1d6, 0x48484a),
        heavy_edge: pair(0xc1c1c7, 0x606064),
        hover: pair(0xe9e9ed, 0x343438),
        picked: pair(0xdceaff, 0x263e5e),
        tab: pair(0xe6effc, 0x233955),
        track: pair(0xeaeaec, 0x303033),
        knob: pair(0xffffff, 0x414145),
        field: pair(0xeaeaec, 0x343438),
        bubble: pair(0xf4f5f7, 0x2a2a2d),
        code: pair(0xf1f1f3, 0x303034),
        accent: pair(0x0057bd, 0x8cc5ff),
        green: pair(0x146537, 0x8bdcaf),
        red: pair(0xab2022, 0xff9c95),
        red_edge: pair(0xf4b6b1, 0x783537),
        red_ground: pair(0xfff1ef, 0x3b2426),
        amber: pair(0xc46f00, 0xffbb55),
        amber_text: pair(0x864700, 0xffcf89),
        amber_ground: pair(0xfff5de, 0x392e1d),
        blue: pair(0x0068d6, 0x64aeff),
        blue_text: pair(0x0052b1, 0x9ecfff),
        blue_ground: pair(0xedf5ff, 0x1e334d),
        added: pair(0xe8f6eb, 0x1d392c),
        removed: pair(0xffeceb, 0x402328),
    }
}

pub(super) static LIGHT: LazyLock<Colors> = LazyLock::new(|| palette(false));
pub(super) static DARK: LazyLock<Colors> = LazyLock::new(|| palette(true));

struct Tinted([Colors; 2]);
impl Global for Tinted {}

pub(super) fn current(cx: &App, dark: bool) -> Colors {
    if let Some(tinted) = cx.try_global::<Tinted>() {
        return tinted.0[usize::from(dark)];
    }
    if dark { *DARK } else { *LIGHT }
}

#[cfg(target_os = "macos")]
fn system_accent() -> Option<Hsla> {
    use objc2_app_kit::{NSColor, NSColorSpace};
    let accent =
        NSColor::controlAccentColor().colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    Some(
        gpui::Rgba {
            r: accent.redComponent() as f32,
            g: accent.greenComponent() as f32,
            b: accent.blueComponent() as f32,
            a: 1.,
        }
        .into(),
    )
}

#[cfg(not(target_os = "macos"))]
fn system_accent() -> Option<Hsla> {
    None
}

/// Keep the system hue but adjust lightness to make text on a selected
/// sidebar row readable even with a bright accent such as yellow.
fn tinted(mut colors: Colors, accent: Hsla, dark: bool) -> Colors {
    let hue = |color: Hsla| Hsla {
        h: accent.h,
        s: color.s.min(accent.s),
        ..color
    };
    colors.picked = hue(colors.picked);
    colors.tab = hue(colors.tab);
    let mut primary = hue(colors.accent);
    for _ in 0..100 {
        if [colors.ground, colors.picked, colors.knob]
            .into_iter()
            .all(|bg| super::colors::contrast(primary, bg) >= 4.6)
        {
            break;
        }
        primary.l = (primary.l + if dark { 0.01 } else { -0.01 }).clamp(0., 1.);
    }
    colors.accent = primary;
    colors
}

fn themes(cx: &mut App) -> String {
    let json = include_str!("native.json").to_string();
    if cx.is_test() {
        return json;
    }
    let Some(accent) = system_accent() else {
        return json;
    };
    let light = tinted(*LIGHT, accent, false);
    let dark = tinted(*DARK, accent, true);
    // The component library loads its palette from JSON. Keep the same
    // primary and selection colours in controls and custom elements.
    let shade = |color: Hsla, target: f32, amount: f32| Hsla {
        l: color.l + (target - color.l) * amount,
        ..color
    };
    let mut themes: serde_json::Value = serde_json::from_str(&json).expect("native theme JSON");
    let hex = |color: Hsla| format!("#{:06x}", u32::from(color.to_rgb()) >> 8);
    for theme in themes["themes"].as_array_mut().expect("native themes") {
        let night = theme["mode"] == "dark";
        let colors = if night { dark } else { light };
        let primary = colors.accent;
        let toward = if night { 1. } else { 0. };
        let controls = &mut theme["colors"];
        for key in [
            "primary.background",
            "caret",
            "link",
            "link.hover",
            "link.active",
            "drag.border",
            "list.highlight.foreground",
            "progress.bar.background",
            "ring",
        ] {
            controls[key] = hex(primary).into();
        }
        for key in [
            "button.active.background",
            "secondary.active.background",
            "list.active.background",
            "sidebar.accent.background",
        ] {
            controls[key] = hex(colors.picked).into();
        }
        for key in ["secondary.background", "accent.background"] {
            controls[key] = hex(colors.tab).into();
        }
        controls["primary.hover.background"] = hex(shade(primary, toward, 0.1)).into();
        controls["primary.active.background"] = hex(shade(primary, toward, 0.2)).into();
        controls["selection.background"] = format!("{}40", hex(accent)).into();
        controls["drop_target.background"] = format!("{}26", hex(accent)).into();
    }
    let json = themes.to_string();
    cx.set_global(Tinted([light, dark]));
    json
}

/// Chooses a pair of themes before the window applies its appearance preferences.
pub fn set_native(enabled: bool, cx: &mut App) {
    let current = &mut cx.global_mut::<super::Typography>().native;
    if *current == enabled {
        return;
    }
    *current = enabled;
    if enabled
        && !ThemeRegistry::global(cx)
            .themes()
            .contains_key("mh Native Light")
    {
        let text = themes(cx);
        ThemeRegistry::global_mut(cx)
            .load_themes_from_str(&text)
            .expect("native.json has themes");
    }
    let registry = ThemeRegistry::global(cx);
    let names = match enabled {
        true => ("mh Native Light", "mh Native Dark"),
        false => ("mh Light", "mh Dark"),
    };
    let light = registry.themes()[names.0].clone();
    let dark = registry.themes()[names.1].clone();
    let theme = Theme::global_mut(cx);
    (theme.light_theme, theme.dark_theme) = (light, dark);
    Theme::change(theme.mode, None, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accents_are_legible_on_a_selection() {
        for hue in 0..36 {
            for dark in [false, true] {
                let accent = Hsla {
                    h: hue as f32 / 36.,
                    s: 1.,
                    l: 0.5,
                    a: 1.,
                };
                let colors = tinted(palette(dark), accent, dark);
                assert!(super::super::colors::contrast(colors.accent, colors.picked) >= 4.5);
            }
        }
    }
}
