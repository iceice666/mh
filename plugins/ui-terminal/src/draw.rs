//! The cells of a terminal as runs of text, and how gpui paints them.
//!
//! The way was tried in `probes/gpui-terminal`: cells that look the same are one run,
//! and a wide character is a run of its own at the place of its cell.

use contract_terminal::TermSize;
use gpui::{
    App, BorderStyle, Bounds, ContentMask, Font, FontStyle, FontWeight, Hsla, Pixels, Rgba,
    SharedString, StrikethroughStyle, TextAlign, TextRun, UnderlineStyle, Window, fill, font,
    outline, point, px, rgb, size,
};
use gpui_component::ActiveTheme as _;
use term_screen::Screen;
use term_screen::alacritty::index::{Column, Line, Point};
use term_screen::alacritty::term::TermMode;
use term_screen::alacritty::term::cell::Flags;
use term_screen::alacritty::vte::ansi::{Color, NamedColor};

/// The size of a terminal before the window knows how much room it has.
pub const DEFAULT_SIZE: TermSize = TermSize {
    columns: 80,
    lines: 24,
};

/// The colors that the theme of the window decides, as `0xRRGGBB`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    pub foreground: u32,
    pub background: u32,
    /// Behind the cells that the user selected.
    pub selection: u32,
}

/// The colors of xterm.
fn palette(index: u8) -> u32 {
    const NAMED: [u32; 16] = [
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666,
        0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
    ];
    match index {
        0..16 => NAMED[index as usize],
        16..232 => {
            let n = index as u32 - 16;
            let level = |n: u32| if n == 0 { 0 } else { 55 + 40 * n };
            (level(n / 36) << 16) | (level(n / 6 % 6) << 8) | level(n % 6)
        }
        _ => {
            let gray = 8 + 10 * (index as u32 - 232);
            (gray << 16) | (gray << 8) | gray
        }
    }
}

/// The color in the middle between two colors.
fn mix(a: u32, b: u32) -> u32 {
    ((a >> 1) & 0x7f7f7f) + ((b >> 1) & 0x7f7f7f)
}

fn color(color: Color, screen: &Screen, colors: &Colors) -> u32 {
    // A program can give a color of the palette another value.
    let set = |index: usize| {
        let rgb = screen.term.colors()[index]?;
        Some(((rgb.r as u32) << 16) | ((rgb.g as u32) << 8) | rgb.b as u32)
    };
    match color {
        Color::Spec(rgb) => ((rgb.r as u32) << 16) | ((rgb.g as u32) << 8) | rgb.b as u32,
        Color::Indexed(index) => set(index as usize).unwrap_or_else(|| palette(index)),
        Color::Named(name) => set(name as usize).unwrap_or(match name {
            NamedColor::Background => colors.background,
            name if (name as usize) < 16 => palette(name as u8),
            _ => colors.foreground,
        }),
    }
}

/// Cells in a line that look the same.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub column: usize,
    pub cells: usize,
    pub text: String,
    pub fg: u32,
    /// `None` is the background of the terminal.
    pub bg: Option<u32>,
    pub is_bold: bool,
    pub is_italic: bool,
    pub has_underline: bool,
    pub has_strikeout: bool,
}

impl Run {
    fn looks(&self) -> (u32, Option<u32>, [bool; 4]) {
        let flags = [
            self.is_bold,
            self.is_italic,
            self.has_underline,
            self.has_strikeout,
        ];
        (self.fg, self.bg, flags)
    }
}

/// What one frame draws.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub lines: Vec<Vec<Run>>,
    /// The line and the column of the cursor, when it shows.
    pub cursor: Option<(usize, usize)>,
    pub colors: Colors,
}

/// The first line of the grid that shows, which is below zero while the user looks at
/// lines that scrolled away.
fn top(screen: &Screen) -> i32 {
    -(screen.term.grid().display_offset() as i32)
}

pub fn frame(screen: &Screen, colors: Colors) -> Frame {
    let grid = screen.term.grid();
    let top = top(screen);
    let selected = screen.term.selection.as_ref();
    let selected = selected.and_then(|selection| selection.to_range(&screen.term));
    let mut lines = Vec::with_capacity(screen.size.lines);
    for line in 0..screen.size.lines {
        let at = Line(top + line as i32);
        let row = &grid[at];
        let mut runs: Vec<Run> = Vec::new();
        for column in 0..screen.size.columns {
            let cell = &row[Column(column)];
            let spacers = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
            if cell.flags.intersects(spacers) {
                continue;
            }
            let fg = color(cell.fg, screen, &colors);
            let bg = color(cell.bg, screen, &colors);
            let (mut fg, mut bg) = match cell.flags.contains(Flags::INVERSE) {
                true => (bg, fg),
                false => (fg, bg),
            };
            if cell.flags.contains(Flags::DIM) {
                fg = mix(fg, bg);
            }
            if cell.flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            let is_selected = selected
                .as_ref()
                .is_some_and(|range| range.contains(Point::new(at, Column(column))));
            if is_selected {
                bg = colors.selection;
            }
            let is_wide = cell.flags.contains(Flags::WIDE_CHAR);
            let new = Run {
                column,
                cells: if is_wide { 2 } else { 1 },
                text: {
                    let mut text = String::from(cell.c);
                    text.extend(cell.zerowidth().into_iter().flatten());
                    text
                },
                fg,
                bg: (bg != colors.background).then_some(bg),
                is_bold: cell.flags.contains(Flags::BOLD),
                is_italic: cell.flags.contains(Flags::ITALIC),
                has_underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                has_strikeout: cell.flags.contains(Flags::STRIKEOUT),
            };
            // A wide character stands alone, so that a font with another width cannot
            // move what follows it.
            match runs.last_mut() {
                Some(last)
                    if !is_wide
                        && last.cells == last.text.chars().count()
                        && last.column + last.cells == column
                        && last.looks() == new.looks() =>
                {
                    last.cells += 1;
                    last.text.push_str(&new.text);
                }
                _ => runs.push(new),
            }
        }
        // Nothing to draw for blanks without a background.
        runs.retain(|run| run.bg.is_some() || !run.text.trim().is_empty());
        lines.push(runs);
    }
    Frame {
        lines,
        cursor: cursor(screen),
        colors,
    }
}

/// The line and the column of the cursor among the lines that show. `None` when the
/// program hides it, or when the user looks at lines that scrolled away.
pub fn cursor(screen: &Screen) -> Option<(usize, usize)> {
    let cursor = screen.term.grid().cursor.point;
    let line = cursor.line.0 - top(screen);
    let is_on_screen = (0..screen.size.lines as i32).contains(&line);
    let shows = screen.term.mode().contains(TermMode::SHOW_CURSOR) && is_on_screen;
    shows.then_some((line as usize, cursor.column.0))
}

/// The lines that show, for a screen reader and for the tests: without the blanks at
/// the end of a line and without the empty lines at the end.
pub fn text(screen: &Screen) -> String {
    let grid = screen.term.grid();
    let top = top(screen);
    let mut lines: Vec<String> = Vec::with_capacity(screen.size.lines);
    for line in 0..screen.size.lines {
        let row = &grid[Line(top + line as i32)];
        let cells = (0..screen.size.columns).map(|column| &row[Column(column)]);
        let mut text = String::new();
        for cell in cells.filter(|cell| !cell.flags.contains(Flags::WIDE_CHAR_SPACER)) {
            text.push(cell.c);
            text.extend(cell.zerowidth().into_iter().flatten());
        }
        lines.push(text.trim_end().to_string());
    }
    let used = lines.iter().rposition(|line| !line.is_empty());
    lines.truncate(used.map_or(0, |last| last + 1));
    lines.join("\n")
}

/// The cells that fit into an area of this size, in pixels. `None` when the area or
/// the cell has no size, as in a panel that is closed.
pub fn fit(width: f32, height: f32, cell_width: f32, line_height: f32) -> Option<TermSize> {
    let sizes = [width, height, cell_width, line_height];
    if sizes.iter().any(|size| !size.is_finite() || *size <= 0.0) {
        return None;
    }
    let count = |room: f32, one: f32| (room / one).floor().clamp(0.0, u16::MAX as f32) as u16;
    let (columns, lines) = (count(width, cell_width), count(height, line_height));
    // Less than one cell is no terminal.
    (columns > 0 && lines > 0).then(|| TermSize { columns, lines }.clamped())
}

/// The column and the line of the cell under a place, which is in pixels from the
/// corner of the terminal. A place outside counts as the nearest cell.
pub fn cell_at(
    x: f32,
    y: f32,
    cell_width: f32,
    line_height: f32,
    size: TermSize,
) -> (usize, usize) {
    let index = |at: f32, one: f32, count: u16| {
        let last = count.saturating_sub(1) as f32;
        match one > 0.0 && at.is_finite() {
            true => (at / one).floor().clamp(0.0, last) as usize,
            false => 0,
        }
    };
    (
        index(x, cell_width, size.columns),
        index(y, line_height, size.lines),
    )
}

/// Whether a place is in the right half of its cell. A selection that starts there
/// begins with the next cell.
pub fn is_right_half(x: f32, cell_width: f32) -> bool {
    cell_width > 0.0 && x.rem_euclid(cell_width) > cell_width / 2.0
}

/// The font of the terminal and the size of a cell.
#[derive(Clone, Debug)]
pub struct Metrics {
    pub font: Font,
    pub font_size: Pixels,
    pub cell_width: Pixels,
    pub line_height: Pixels,
}

pub fn metrics(window: &mut Window, cx: &App) -> Metrics {
    let theme = cx.theme();
    let (font, font_size) = (font(theme.mono_font_family.clone()), theme.mono_font_size);
    let id = window.text_system().resolve_font(&font);
    let advance = window.text_system().em_advance(id, font_size);
    // A font without an `m` is no font for a terminal, but the cells still need a size.
    let cell_width = advance
        .ok()
        .filter(|width| *width > px(0.))
        .unwrap_or(font_size * 0.6);
    Metrics {
        font,
        font_size,
        cell_width,
        line_height: (font_size * 1.3).round(),
    }
}

fn solid(color: u32) -> Hsla {
    Hsla::from(rgb(color))
}

/// A color of the theme without its transparency, as it looks on `under`.
fn flat(color: Hsla, under: u32) -> u32 {
    let (color, under) = (Rgba::from(color), rgb(under));
    let part = |over: f32, under: f32| {
        let seen = over * color.a + under * (1.0 - color.a);
        (seen.clamp(0.0, 1.0) * 255.0).round() as u32
    };
    (part(color.r, under.r) << 16) | (part(color.g, under.g) << 8) | part(color.b, under.b)
}

/// The colors of the theme for the terminal.
pub fn colors(cx: &App) -> Colors {
    let theme = cx.theme();
    let background = flat(theme.background, 0xffffff);
    Colors {
        foreground: flat(theme.foreground, background),
        background,
        selection: flat(theme.selection, background),
    }
}

/// Paints a frame into `bounds`. `marked` is a text that an input method has not
/// finished: it shows at the cursor.
pub fn paint(
    bounds: Bounds<Pixels>,
    frame: &Frame,
    metrics: &Metrics,
    marked: Option<&str>,
    is_focused: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let (cell, line_height) = (metrics.cell_width, metrics.line_height);
    let mask = ContentMask { bounds };
    window.with_content_mask(Some(mask), |window| {
        window.paint_quad(fill(bounds, solid(frame.colors.background)));
        for (line, runs) in frame.lines.iter().enumerate() {
            let y = bounds.origin.y + line_height * line as f32;
            if y > bounds.bottom() {
                break;
            }
            for run in runs {
                let origin = point(bounds.origin.x + cell * run.column as f32, y);
                if let Some(bg) = run.bg {
                    let area = Bounds::new(origin, size(cell * run.cells as f32, line_height));
                    window.paint_quad(fill(area, solid(bg)));
                }
                if run.text.trim().is_empty() {
                    continue;
                }
                let style = TextRun {
                    len: run.text.len(),
                    font: Font {
                        weight: match run.is_bold {
                            true => FontWeight::BOLD,
                            false => FontWeight::NORMAL,
                        },
                        style: match run.is_italic {
                            true => FontStyle::Italic,
                            false => FontStyle::Normal,
                        },
                        ..metrics.font.clone()
                    },
                    color: solid(run.fg),
                    background_color: None,
                    underline: run.has_underline.then(|| UnderlineStyle {
                        thickness: px(1.),
                        color: Some(solid(run.fg)),
                        wavy: false,
                    }),
                    strikethrough: run.has_strikeout.then(|| StrikethroughStyle {
                        thickness: px(1.),
                        color: Some(solid(run.fg)),
                    }),
                };
                let text = SharedString::from(run.text.clone());
                let system = window.text_system();
                let shaped = system.shape_line(text, metrics.font_size, &[style], None);
                // An error means that a glyph could not be drawn. The rest still shows.
                let _ = shaped.paint(origin, line_height, TextAlign::Left, None, window, cx);
            }
        }
        let Some((line, column)) = frame.cursor else {
            return;
        };
        let origin = bounds.origin + point(cell * column as f32, line_height * line as f32);
        let foreground = solid(frame.colors.foreground);
        if let Some(marked) = marked.filter(|marked| !marked.is_empty()) {
            let style = TextRun {
                len: marked.len(),
                font: metrics.font.clone(),
                color: foreground,
                background_color: Some(solid(frame.colors.background)),
                underline: Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(foreground),
                    wavy: false,
                }),
                strikethrough: None,
            };
            let text = SharedString::from(marked.replace('\n', " "));
            let system = window.text_system();
            let shaped = system.shape_line(text, metrics.font_size, &[style], None);
            let _ = shaped.paint(origin, line_height, TextAlign::Left, None, window, cx);
            return;
        }
        let area = Bounds::new(origin, size(cell, line_height));
        // A terminal that does not get the keys has an empty cursor.
        match is_focused {
            true => window.paint_quad(fill(area, foreground.opacity(0.5))),
            false => window.paint_quad(outline(area, foreground.opacity(0.5), BorderStyle::Solid)),
        }
    });
}

#[cfg(test)]
mod tests {
    use term_screen::Size;
    use term_screen::alacritty::grid::Scroll;
    use term_screen::alacritty::index::Side;
    use term_screen::alacritty::selection::{Selection, SelectionType};

    use super::*;

    const COLORS: Colors = Colors {
        foreground: 0xd8d8d8,
        background: 0x181818,
        selection: 0x264f78,
    };

    fn screen(columns: usize, lines: usize, bytes: &str) -> Screen {
        let mut screen = Screen::new(Size { columns, lines });
        screen.feed(bytes.as_bytes());
        screen
    }

    #[test]
    fn the_cells_that_fit() {
        let size = |columns, lines| Some(TermSize { columns, lines });
        assert_eq!(fit(800.0, 360.0, 8.0, 18.0), size(100, 20));
        // A part of a cell is no cell.
        assert_eq!(fit(807.9, 377.0, 8.0, 18.0), size(100, 20));
        // A terminal has two columns at least.
        assert_eq!(fit(9.0, 20.0, 8.0, 18.0), size(2, 1));
        assert_eq!(fit(1e9, 1e9, 8.0, 18.0), size(1000, 500));
        for nothing in [
            fit(0.0, 300.0, 8.0, 18.0),
            fit(300.0, -1.0, 8.0, 18.0),
            fit(300.0, 300.0, 0.0, 18.0),
            fit(300.0, 10.0, 8.0, 18.0),
            fit(f32::NAN, 300.0, 8.0, 18.0),
        ] {
            assert_eq!(nothing, None);
        }
    }

    #[test]
    fn the_cell_under_the_mouse() {
        let size = TermSize {
            columns: 80,
            lines: 24,
        };
        assert_eq!(cell_at(0.0, 0.0, 8.0, 18.0, size), (0, 0));
        assert_eq!(cell_at(79.9, 89.0, 8.0, 18.0, size), (9, 4));
        assert_eq!(cell_at(80.0, 90.0, 8.0, 18.0, size), (10, 5));
        // Outside, while the user drags.
        assert_eq!(cell_at(-5.0, -5.0, 8.0, 18.0, size), (0, 0));
        assert_eq!(cell_at(9999.0, 9999.0, 8.0, 18.0, size), (79, 23));
        assert_eq!(cell_at(10.0, 10.0, 0.0, 0.0, size), (0, 0));
        assert!(!is_right_half(3.0, 8.0) && is_right_half(5.0, 8.0));
        assert!(is_right_half(13.0, 8.0) && !is_right_half(5.0, 0.0));
    }

    #[test]
    fn cells_that_look_the_same_are_one_run() {
        let screen = screen(20, 3, "ab \x1b[1;31mred\x1b[0m\r\n\x1b[44m  \x1b[0m x");
        let frame = frame(&screen, COLORS);
        let first: Vec<(usize, &str, bool)> = frame.lines[0]
            .iter()
            .map(|run| (run.column, run.text.as_str(), run.is_bold))
            .collect();
        // The blanks after the text are not drawn.
        assert_eq!(first, [(0, "ab ", false), (3, "red", true)]);
        assert_eq!(frame.lines[0][1].fg, 0xcd3131);
        assert_eq!(frame.lines[0][0].bg, None);
        let second = &frame.lines[1];
        assert_eq!(
            (second[0].text.as_str(), second[0].bg),
            ("  ", Some(0x2472c8))
        );
        assert_eq!((second[1].column, second[1].text.trim()), (2, "x"));
        assert!(frame.lines[2].is_empty());
        assert_eq!(frame.cursor, Some((1, 4)));
        assert_eq!(text(&screen), "ab red\n   x");
    }

    #[test]
    fn a_wide_character_is_a_run_of_its_own() {
        let screen = screen(20, 2, "a漢字b");
        let frame = frame(&screen, COLORS);
        let runs: Vec<(usize, usize, &str)> = frame.lines[0]
            .iter()
            .map(|run| (run.column, run.cells, run.text.as_str()))
            .collect();
        assert_eq!(runs[..3], [(0, 1, "a"), (1, 2, "漢"), (3, 2, "字")]);
        // What follows starts at its own cell, whatever the width of the glyphs is.
        assert_eq!((runs[3].0, runs[3].2.trim_end()), (5, "b"));
        assert_eq!(text(&screen), "a漢字b");
    }

    #[test]
    fn inverse_dim_and_a_hidden_cursor() {
        let screen = screen(10, 2, "\x1b[7mi\x1b[0m\x1b[2md\x1b[0m\x1b[?25l");
        let frame = frame(&screen, COLORS);
        let runs = &frame.lines[0];
        assert_eq!((runs[0].fg, runs[0].bg), (0x181818, Some(0xd8d8d8)));
        assert_eq!(runs[1].fg, mix(0xd8d8d8, 0x181818));
        assert_eq!(frame.cursor, None);
    }

    #[test]
    fn the_lines_that_scrolled_away_and_a_selection() {
        let mut screen = screen(10, 3, "one\r\ntwo\r\nthree\r\nfour\r\nfive");
        assert_eq!(text(&screen), "three\nfour\nfive");
        screen.term.scroll_display(Scroll::Delta(2));
        assert_eq!(text(&screen), "one\ntwo\nthree");
        // The cursor is below what shows.
        assert_eq!(frame(&screen, COLORS).cursor, None);

        // The user selects `wo` in the line that is second now.
        let start = Point::new(Line(-1), Column(1));
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(Point::new(Line(-1), Column(2)), Side::Right);
        screen.term.selection = Some(selection);
        let frame = frame(&screen, COLORS);
        let second: Vec<(&str, Option<u32>)> = frame.lines[1]
            .iter()
            .map(|run| (run.text.as_str(), run.bg))
            .collect();
        assert_eq!(second, [("t", None), ("wo", Some(COLORS.selection))]);
        assert_eq!(screen.term.selection_to_string().as_deref(), Some("wo"));
    }

    #[test]
    fn the_palette_of_xterm() {
        assert_eq!(palette(1), 0xcd3131);
        assert_eq!(palette(16), 0x000000);
        assert_eq!(palette(196), 0xff0000);
        assert_eq!(palette(231), 0xffffff);
        assert_eq!(palette(232), 0x080808);
        assert_eq!(palette(255), 0xeeeeee);
    }
}
