//! The state of a terminal, and a way to write it down as bytes that draw it again.
//!
//! The agent keeps it to make snapshots, and the window keeps it to draw. What real
//! programs do with it is in `plans/milestones.md`, "終端機的元件的結果".

pub use alacritty_terminal as alacritty;

use std::sync::{Arc, Mutex, PoisonError};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor};

/// The lines that a terminal keeps after they scrolled away.
pub const HISTORY: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub columns: usize,
    pub lines: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// Keeps what the terminal wants to say to the program: answers to its questions.
#[derive(Clone, Default)]
pub struct Listener {
    pub replies: Arc<Mutex<Vec<u8>>>,
    pub title: Arc<Mutex<Option<String>>>,
}

impl Listener {
    fn set_title(&self, title: Option<String>) {
        *self.title.lock().unwrap_or_else(PoisonError::into_inner) = title;
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => {
                let mut replies = self.replies.lock().unwrap_or_else(PoisonError::into_inner);
                replies.extend(text.bytes());
            }
            Event::Title(title) => self.set_title(Some(title)),
            Event::ResetTitle => self.set_title(None),
            _ => {}
        }
    }
}

pub struct Screen {
    pub term: Term<Listener>,
    parser: Processor,
    pub listener: Listener,
    pub size: Size,
}

/// What a cell looks like, without the character.
#[derive(Clone, PartialEq)]
struct Style {
    fg: Color,
    bg: Color,
    flags: Flags,
    underline: Option<Color>,
}

const PLAIN: Style = Style {
    fg: Color::Named(NamedColor::Foreground),
    bg: Color::Named(NamedColor::Background),
    flags: Flags::empty(),
    underline: None,
};

/// The flags that say how a cell looks. The others say where it is in its line.
const LOOKS: Flags = Flags::from_bits_truncate(
    Flags::INVERSE.bits()
        | Flags::BOLD.bits()
        | Flags::ITALIC.bits()
        | Flags::DIM.bits()
        | Flags::HIDDEN.bits()
        | Flags::STRIKEOUT.bits()
        | Flags::ALL_UNDERLINES.bits(),
);

fn style(cell: &Cell) -> Style {
    Style {
        fg: cell.fg,
        bg: cell.bg,
        flags: cell.flags & LOOKS,
        underline: cell.underline_color(),
    }
}

fn color(out: &mut Vec<String>, color: Color, base: u16) {
    match color {
        Color::Named(name) => match name as u16 {
            n @ 0..8 => out.push((base + n).to_string()),
            n @ 8..16 => out.push((base + 60 + n - 8).to_string()),
            _ => out.push((base + 9).to_string()),
        },
        Color::Indexed(index) => out.push(format!("{};5;{index}", base + 8)),
        Color::Spec(rgb) => out.push(format!("{};2;{};{};{}", base + 8, rgb.r, rgb.g, rgb.b)),
    }
}

/// The sequence that sets this style, from any style before.
fn sgr(style: &Style) -> String {
    let mut parts = vec!["0".to_string()];
    let flags = [
        (Flags::BOLD, "1"),
        (Flags::DIM, "2"),
        (Flags::ITALIC, "3"),
        (Flags::UNDERLINE, "4"),
        (Flags::DOUBLE_UNDERLINE, "4:2"),
        (Flags::UNDERCURL, "4:3"),
        (Flags::DOTTED_UNDERLINE, "4:4"),
        (Flags::DASHED_UNDERLINE, "4:5"),
        (Flags::INVERSE, "7"),
        (Flags::HIDDEN, "8"),
        (Flags::STRIKEOUT, "9"),
    ];
    for (flag, code) in flags {
        if style.flags.contains(flag) {
            parts.push(code.to_string());
        }
    }
    if style.fg != PLAIN.fg {
        color(&mut parts, style.fg, 30);
    }
    if style.bg != PLAIN.bg {
        color(&mut parts, style.bg, 40);
    }
    match style.underline {
        Some(Color::Indexed(index)) => parts.push(format!("58:5:{index}")),
        Some(Color::Spec(rgb)) => parts.push(format!("58:2::{}:{}:{}", rgb.r, rgb.g, rgb.b)),
        _ => {}
    }
    format!("\x1b[{}m", parts.join(";"))
}

impl Screen {
    pub fn new(size: Size) -> Self {
        let listener = Listener::default();
        let config = Config {
            scrolling_history: HISTORY,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &size, listener.clone()),
            parser: Processor::new(),
            listener,
            size,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    pub fn resize(&mut self, size: Size) {
        self.size = size;
        self.term.resize(size);
    }

    /// What the terminal answers to the program since the last call. Only one terminal
    /// may send its answers: a second one that reads the same output drops them.
    pub fn replies(&self) -> Vec<u8> {
        let mut replies = self
            .listener
            .replies
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut replies)
    }

    /// What the program says about itself.
    pub fn title(&self) -> Option<String> {
        let title = self
            .listener
            .title
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        title.clone()
    }

    /// The lines on the screen, as text.
    pub fn text(&self) -> Vec<String> {
        let grid = self.term.grid();
        let lines = (0..self.size.lines as i32).map(|line| {
            let row = &grid[Line(line)];
            let text: String = (0..self.size.columns)
                .map(|column| &row[Column(column)])
                .filter(|cell| !cell.flags.contains(Flags::WIDE_CHAR_SPACER))
                .map(|cell| cell.c)
                .collect();
            text.trim_end().to_string()
        });
        lines.collect()
    }

    /// The lines of the grid in front, with those that scrolled away, as bytes that a
    /// new terminal of the same size turns into the same grid.
    fn grid_bytes(&self, out: &mut Vec<u8>) {
        let grid = self.term.grid();
        let first = -(grid.history_size() as i32);
        let last = self.size.lines as i32 - 1;
        let mut now = PLAIN;
        for line in first..=last {
            let row = &grid[Line(line)];
            // A line that goes on in the next one is full, and wraps by itself.
            let wraps = row[Column(self.size.columns - 1)]
                .flags
                .contains(Flags::WRAPLINE);
            let mut end = self.size.columns;
            while !wraps && end > 0 {
                let cell = &row[Column(end - 1)];
                let is_blank = cell.c == ' ' && style(cell) == PLAIN && cell.extra.is_none();
                if !is_blank {
                    break;
                }
                end -= 1;
            }
            for column in 0..end {
                let cell = &row[Column(column)];
                let spacers = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
                if cell.flags.intersects(spacers) {
                    continue;
                }
                let wanted = style(cell);
                if wanted != now {
                    out.extend(sgr(&wanted).bytes());
                    now = wanted;
                }
                let mut text = String::from(cell.c);
                text.extend(cell.zerowidth().into_iter().flatten());
                out.extend(text.bytes());
            }
            if !wraps && line != last {
                // The rest of the line must not get the background of this style.
                if now.bg != PLAIN.bg {
                    out.extend(b"\x1b[0m");
                    now = PLAIN;
                }
                out.extend(b"\r\n");
            }
        }
        let cursor = grid.cursor.point;
        let at = format!("\x1b[0m\x1b[{};{}H", cursor.line.0 + 1, cursor.column.0 + 1);
        out.extend(at.bytes());
        out.extend(sgr(&style(&grid.cursor.template)).bytes());
    }

    /// Bytes that draw the terminal as it is now on a new terminal of the same size.
    pub fn snapshot(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let mode = *self.term.mode();
        if mode.contains(TermMode::ALT_SCREEN) {
            // The other screen is still there, and comes back when the program ends.
            let front = self.term.grid().clone();
            self.term.swap_alt();
            self.grid_bytes(&mut out);
            self.term.swap_alt();
            // The swap back emptied it.
            *self.term.grid_mut() = front;
            out.extend(b"\x1b[?1049h");
        }
        self.grid_bytes(&mut out);
        let modes: [(TermMode, &str, bool); 12] = [
            (TermMode::SHOW_CURSOR, "?25", true),
            (TermMode::APP_CURSOR, "?1", false),
            (TermMode::ORIGIN, "?6", false),
            (TermMode::LINE_WRAP, "?7", true),
            (TermMode::MOUSE_REPORT_CLICK, "?1000", false),
            (TermMode::MOUSE_DRAG, "?1002", false),
            (TermMode::MOUSE_MOTION, "?1003", false),
            (TermMode::FOCUS_IN_OUT, "?1004", false),
            (TermMode::UTF8_MOUSE, "?1005", false),
            (TermMode::SGR_MOUSE, "?1006", false),
            (TermMode::ALTERNATE_SCROLL, "?1007", true),
            (TermMode::BRACKETED_PASTE, "?2004", false),
        ];
        for (flag, number, default) in modes {
            let is_on = mode.contains(flag);
            if is_on != default {
                let end = if is_on { 'h' } else { 'l' };
                out.extend(format!("\x1b[{number}{end}").bytes());
            }
        }
        if mode.contains(TermMode::APP_KEYPAD) {
            out.extend(b"\x1b=");
        }
        if mode.contains(TermMode::INSERT) {
            out.extend(b"\x1b[4h");
        }
        if let Some(title) = self.title() {
            out.extend(format!("\x1b]0;{title}\x07").bytes());
        }
        out
    }

    /// Everything that a person can see or that changes what a key does, to compare
    /// two terminals.
    pub fn everything(&self) -> (Vec<(String, Vec<Looks>)>, Point, TermMode) {
        let grid = self.term.grid();
        let first = -(grid.history_size() as i32);
        let lines = (first..self.size.lines as i32).map(|line| {
            let row = &grid[Line(line)];
            let cells = (0..self.size.columns).map(|column| &row[Column(column)]);
            let text: String = cells.clone().map(|cell| cell.c).collect();
            let styles = cells.map(|cell| (cell.fg, cell.bg, cell.flags)).collect();
            (text, styles)
        });
        (lines.collect(), grid.cursor.point, *self.term.mode())
    }
}

/// The colors and the flags of a cell.
pub type Looks = (Color, Color, Flags);
