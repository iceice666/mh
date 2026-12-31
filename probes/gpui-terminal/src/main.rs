//! Probe before step 7: a terminal that `alacritty_terminal` parses and gpui draws.
//!
//!   cd probes/gpui-terminal && cargo run --release -- <directory for the pictures>
//!
//! No window appears: gpui draws into a texture, and the pictures go to the directory.
//! The programs run in a real pseudo terminal.

mod screen;

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color, NamedColor};
use gpui::{
    AppContext as _, Bounds, Context, Entity, Font, FontStyle, FontWeight, HeadlessAppContext,
    Hsla, IntoElement, Pixels, Render, Rgba, SharedString, Styled as _, TextAlign, TextRun,
    UnderlineStyle, Window, canvas, fill, font, point, px, rgb, size,
};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::screen::{Screen, Size};

const FONT: &str = "Menlo";
const FONT_SIZE: f32 = 14.0;
const LINE_HEIGHT: f32 = 18.0;
const FOREGROUND: u32 = 0xd8d8d8;
const BACKGROUND: u32 = 0x181818;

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

fn color(color: Color, screen: &Screen) -> u32 {
    let set = |index: usize| {
        let rgb = screen.term.colors()[index]?;
        Some(((rgb.r as u32) << 16) | ((rgb.g as u32) << 8) | rgb.b as u32)
    };
    match color {
        Color::Spec(rgb) => ((rgb.r as u32) << 16) | ((rgb.g as u32) << 8) | rgb.b as u32,
        Color::Indexed(index) => set(index as usize).unwrap_or_else(|| palette(index)),
        Color::Named(name) => set(name as usize).unwrap_or(match name {
            NamedColor::Background => BACKGROUND,
            name if (name as usize) < 16 => palette(name as u8),
            _ => FOREGROUND,
        }),
    }
}

/// Cells in a line that look the same.
#[derive(Clone)]
struct Run {
    column: usize,
    cells: usize,
    text: String,
    fg: u32,
    bg: Option<u32>,
    bold: bool,
    italic: bool,
    underline: bool,
}

struct Frame {
    lines: Vec<Vec<Run>>,
    /// The cell of the cursor, when it shows.
    cursor: Option<(usize, usize)>,
}

fn frame(screen: &Screen) -> Frame {
    let grid = screen.term.grid();
    let mut lines = Vec::with_capacity(screen.size.lines);
    for line in 0..screen.size.lines {
        let row = &grid[Line(line as i32)];
        let mut runs: Vec<Run> = Vec::new();
        for column in 0..screen.size.columns {
            let cell = &row[Column(column)];
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let (mut fg, mut bg) = (color(cell.fg, screen), color(cell.bg, screen));
            if cell.flags.contains(Flags::INVERSE) {
                (fg, bg) = (bg, fg);
            }
            if cell.flags.contains(Flags::DIM) {
                fg = (fg >> 1) & 0x7f7f7f;
            }
            if cell.flags.contains(Flags::HIDDEN) {
                fg = bg;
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
                bg: (bg != BACKGROUND).then_some(bg),
                bold: cell.flags.contains(Flags::BOLD),
                italic: cell.flags.contains(Flags::ITALIC),
                underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
            };
            // A wide character stands alone, so that a font with another width cannot
            // move what follows it.
            match runs.last_mut() {
                Some(last)
                    if !is_wide
                        && last.cells == last.text.chars().count()
                        && last.column + last.cells == column
                        && (last.fg, last.bg, last.bold, last.italic, last.underline)
                            == (new.fg, new.bg, new.bold, new.italic, new.underline) =>
                {
                    last.cells += 1;
                    last.text.push_str(&new.text);
                }
                _ => runs.push(new),
            }
        }
        // Nothing to draw for blanks without a background.
        runs.retain(|run| run.bg.is_some() || run.text.trim() != "");
        lines.push(runs);
    }
    let cursor = grid.cursor.point;
    let shows = screen.term.mode().contains(TermMode::SHOW_CURSOR) && cursor.line.0 >= 0;
    Frame {
        lines,
        cursor: shows.then_some((cursor.line.0 as usize, cursor.column.0)),
    }
}

fn hsla(color: u32) -> Hsla {
    Hsla::from(Rgba::from(rgb(color)))
}

fn paint(bounds: Bounds<Pixels>, frame: &Frame, window: &mut Window, cx: &mut gpui::App) {
    let (font_size, line_height) = (px(FONT_SIZE), px(LINE_HEIGHT));
    let base = font(FONT);
    let font_id = window.text_system().resolve_font(&base);
    let cell = window.text_system().em_advance(font_id, font_size).unwrap();
    window.paint_quad(fill(bounds, hsla(BACKGROUND)));
    for (line, runs) in frame.lines.iter().enumerate() {
        let y = bounds.origin.y + line_height * line as f32;
        for run in runs {
            let origin = point(bounds.origin.x + cell * run.column as f32, y);
            if let Some(bg) = run.bg {
                let area = Bounds::new(origin, size(cell * run.cells as f32, line_height));
                window.paint_quad(fill(area, hsla(bg)));
            }
            if run.text.trim().is_empty() {
                continue;
            }
            let style = TextRun {
                len: run.text.len(),
                font: Font {
                    weight: if run.bold { FontWeight::BOLD } else { FontWeight::NORMAL },
                    style: if run.italic { FontStyle::Italic } else { FontStyle::Normal },
                    ..base.clone()
                },
                color: hsla(run.fg),
                background_color: None,
                underline: run.underline.then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(hsla(run.fg)),
                    wavy: false,
                }),
                strikethrough: None,
            };
            let text = SharedString::from(run.text.clone());
            let shaped = window.text_system().shape_line(text, font_size, &[style], None);
            let _ = shaped.paint(origin, line_height, TextAlign::Left, None, window, cx);
        }
    }
    if let Some((line, column)) = frame.cursor {
        let origin = bounds.origin + point(cell * column as f32, line_height * line as f32);
        let area = Bounds::new(origin, size(cell, line_height));
        window.paint_quad(fill(area, hsla(FOREGROUND).opacity(0.5)));
    }
}

struct View {
    screen: Screen,
}

impl Render for View {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let frame = frame(&self.screen);
        canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| paint(bounds, &frame, window, cx),
        )
        .size_full()
    }
}

/// A program in a pseudo terminal.
struct Pty {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn std::io::Write + Send>,
    output: Receiver<Vec<u8>>,
}

impl Pty {
    fn spawn(size: Size, dir: &Path) -> Self {
        let pty = native_pty_system()
            .openpty(PtySize {
                rows: size.lines as u16,
                cols: size.columns as u16,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.cwd(dir);
        command.env("TERM", "xterm-256color");
        command.env("PS1", "$ ");
        command.env("LANG", "en_US.UTF-8");
        command.env_remove("ENV");
        pty.slave.spawn_command(command).unwrap();
        let mut reader = pty.master.try_clone_reader().unwrap();
        let (send, output) = channel();
        std::thread::spawn(move || {
            let mut buffer = vec![0; 64 * 1024];
            while let Ok(n) = reader.read(&mut buffer) {
                if n == 0 || send.send(buffer[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            writer: pty.master.take_writer().unwrap(),
            master: pty.master,
            output,
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).unwrap();
        self.writer.flush().unwrap();
    }

    /// Reads until the program has been quiet for a moment. Returns what it wrote.
    fn read(&mut self, quiet: Duration) -> Vec<u8> {
        let mut all = Vec::new();
        let start = Instant::now();
        loop {
            match self.output.recv_timeout(quiet) {
                Ok(bytes) => all.extend(bytes),
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return all,
            }
            if start.elapsed() > Duration::from_secs(10) {
                return all;
            }
        }
    }

    fn resize(&mut self, size: Size) {
        let size = PtySize {
            rows: size.lines as u16,
            cols: size.columns as u16,
            pixel_width: 0,
            pixel_height: 0,
        };
        self.master.resize(size).unwrap();
    }
}

struct Probe {
    cx: HeadlessAppContext,
    window: gpui::AnyWindowHandle,
    view: Entity<View>,
    pty: Pty,
    /// A second terminal, like the one of a window that connected late: it got a
    /// snapshot, and after that the same bytes as the first one.
    late: Option<Screen>,
    out: PathBuf,
}

impl Probe {
    /// Gives what the program wrote to the terminals, and the answers of the first
    /// terminal to the program.
    fn pump(&mut self, quiet: u64) {
        for _ in 0..4 {
            let bytes = self.pty.read(Duration::from_millis(quiet));
            if bytes.is_empty() {
                break;
            }
            let replies = self.view.update(&mut self.cx, |view, cx| {
                view.screen.feed(&bytes);
                cx.notify();
                view.screen.replies()
            });
            if let Some(late) = &mut self.late {
                late.feed(&bytes);
                // Only one terminal may answer, or the program hears everything twice.
                late.replies();
            }
            if !replies.is_empty() {
                self.pty.write(&replies);
            }
        }
    }

    fn keys(&mut self, keys: &str, quiet: u64) {
        self.pty.write(keys.as_bytes());
        self.pump(quiet);
    }

    fn draw(&mut self) -> Duration {
        let start = Instant::now();
        self.cx.run_until_parked();
        let window = self.window;
        self.cx
            .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        self.cx.capture_screenshot(window).unwrap();
        start.elapsed()
    }

    fn picture(&mut self, name: &str) {
        self.cx.run_until_parked();
        let window = self.window;
        self.cx
            .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        let image = self.cx.capture_screenshot(window).unwrap();
        let file = self.out.join(name);
        image.save(&file).unwrap();
        println!("  picture {}", file.display());
    }

    fn text(&mut self) -> Vec<String> {
        self.view.update(&mut self.cx, |view, _| view.screen.text())
    }

    /// Makes a new terminal from a snapshot, and says whether it is like the first.
    fn snapshot(&mut self, what: &str) {
        let (bytes, size, same, before) = self.view.update(&mut self.cx, |view, _| {
            let before = view.screen.everything();
            let start = Instant::now();
            let bytes = view.screen.snapshot();
            let took = start.elapsed();
            // Taking it must not change the terminal.
            let same = view.screen.everything() == before;
            println!("  snapshot {what}: {} bytes in {took:.1?}", bytes.len());
            (bytes, view.screen.size, same, before)
        });
        assert!(same, "the snapshot changed the terminal");
        let mut late = Screen::new(size);
        late.feed(&bytes);
        let after = late.everything();
        if after == before {
            println!("  a new terminal from it is the same: {} lines", before.0.len());
        } else {
            let different = before.0.iter().zip(&after.0).filter(|(a, b)| a != b).count();
            println!(
                "  DIFFERENT: {different} of {} lines, cursor {:?} and {:?}, modes {:?} and {:?}",
                before.0.len(),
                before.1,
                after.1,
                before.2,
                after.2
            );
            for (a, b) in before.0.iter().zip(&after.0).filter(|(a, b)| a != b).take(3) {
                println!("    {:?}\n    {:?}", a.0.trim_end(), b.0.trim_end());
            }
        }
        self.late = Some(late);
    }

    /// Whether the terminal that started from a snapshot still shows the same.
    fn compare(&mut self, what: &str) {
        let first = self.view.update(&mut self.cx, |view, _| view.screen.everything());
        let late = self.late.as_ref().unwrap().everything();
        let visible = |all: &(Vec<(String, Vec<screen::Style2>)>, _, _), lines: usize| {
            all.0[all.0.len() - lines..].to_vec()
        };
        let lines = self.late.as_ref().unwrap().size.lines;
        println!(
            "  {what}: screen the same: {}, with history: {}, modes: {}",
            visible(&first, lines) == visible(&late, lines),
            first.0 == late.0,
            first.2 == late.2
        );
    }

    fn resize(&mut self, size: Size) {
        self.pty.resize(size);
        self.view.update(&mut self.cx, |view, cx| {
            view.screen.resize(size);
            cx.notify();
        });
        if let Some(late) = &mut self.late {
            late.resize(size);
        }
        self.pump(300);
    }
}

fn report(name: &str, mut times: Vec<Duration>) {
    times.sort();
    let at = |part: f64| times[((times.len() - 1) as f64 * part) as usize].as_secs_f64() * 1e3;
    println!(
        "  {name:34} {:4} frames  median {:6.2} ms  p95 {:6.2} ms  max {:6.2} ms",
        times.len(),
        at(0.5),
        at(0.95),
        at(1.0)
    );
}

fn main() {
    let out = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "pictures".into()));
    std::fs::create_dir_all(&out).unwrap();
    let work = std::env::temp_dir().join(format!("mh-probe-terminal-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("code.rs"), include_str!("screen.rs")).unwrap();
    let styles = r#"
printf '16 colors: '; for c in 0 1 2 3 4 5 6 7; do printf '\033[4%sm  \033[0m' $c; done
for c in 0 1 2 3 4 5 6 7; do printf '\033[10%sm  \033[0m' $c; done; echo
printf '256 colors: '; for c in 16 52 88 124 160 196 202 208 214 220 226 190 154 118 82 46; do printf '\033[48;5;%sm  \033[0m' $c; done; echo
printf 'true color: '; for c in 0 32 64 96 128 160 192 224 255; do printf '\033[48;2;%s;80;%sm   \033[0m' $c $((255-c)); done; echo
printf '\033[1mbold\033[0m \033[3mitalic\033[0m \033[4munderline\033[0m \033[7minverse\033[0m \033[2mdim\033[0m \033[1;3;31mbold italic red\033[0m\n'
printf 'wide: 漢字かな한글 | after\n'
printf 'cell: 1234567890123 | after\n'
printf 'emoji: 😀🚀 | after\n'
printf 'combining: e\314\201 a\314\210 | after\n'
printf 'box: ┌─┬─┐ │ ├─┼─┤ └─┴─┘ ▁▂▃▄▅▆▇█\n'
"#;
    std::fs::write(work.join("styles.sh"), styles).unwrap();

    let grid = size_of(110, 34);
    let text_system = gpui_platform::current_platform(true).text_system();
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), || {
        gpui_platform::current_headless_renderer()
    });
    let mut view = None;
    let pixels = size(px(110.0 * 8.5), px(34.0 * LINE_HEIGHT));
    let window = cx
        .open_window(pixels, |_, cx| {
            let made = cx.new(|_| View {
                screen: Screen::new(size_of(110, 34)),
            });
            view = Some(made.clone());
            made
        })
        .unwrap();
    let mut probe = Probe {
        cx,
        window: window.into(),
        view: view.unwrap(),
        pty: Pty::spawn(grid, &work),
        late: None,
        out,
    };
    probe.pump(400);

    println!("colors, styles and wide characters");
    probe.keys("sh styles.sh\r", 400);
    probe.picture("styles.png");
    for line in probe.text().iter().filter(|line| line.contains("after")) {
        println!("  {line}");
    }
    probe.snapshot("of the styles");

    println!("a program on the whole screen: vim");
    probe.keys("ls -la\r", 300);
    probe.keys("vim -u NONE -N '+syntax on' '+set number' code.rs\r", 800);
    probe.picture("vim.png");
    let top = probe.text()[0].clone();
    println!("  first line: {top:?}");
    // A window connects now, while vim is open.
    probe.snapshot("with vim open");
    probe.keys(":vsplit\r", 400);
    probe.keys("\x04\x04", 400);
    probe.picture("vim-split.png");
    probe.compare("after more keys");
    probe.resize(size_of(90, 28));
    probe.picture("vim-smaller.png");
    probe.compare("after a resize");
    probe.resize(size_of(110, 34));
    probe.keys(":qa!\r", 500);
    probe.compare("after vim ended");
    let back = probe.text();
    let has_listing = back.iter().any(|line| line.contains("styles.sh"));
    println!("  the lines from before vim are back: {has_listing}");
    probe.picture("after-vim.png");

    println!("less and top");
    probe.keys("less -N code.rs\r", 500);
    probe.keys(" ", 300);
    probe.picture("less.png");
    probe.snapshot("with less open");
    probe.keys("q", 300);
    probe.keys("top\r", 1500);
    probe.picture("top.png");
    probe.snapshot("with top open");
    probe.keys("q", 500);
    probe.compare("after top ended");

    println!("lines that scrolled away");
    probe.keys("clear; seq 1 3000\r", 600);
    probe.snapshot("with 3000 lines");

    println!("the mouse");
    probe.keys("printf '\\033[?1000h\\033[?1006h'; cat -v\r", 400);
    let mode = probe.view.update(&mut probe.cx, |view, _| *view.screen.term.mode());
    let wants = mode.contains(TermMode::MOUSE_REPORT_CLICK) && mode.contains(TermMode::SGR_MOUSE);
    println!("  the program asked for clicks in the SGR form: {wants}");
    // A click on column 10, line 5: press and release of the left button.
    probe.keys("\x1b[<0;10;5M\x1b[<0;10;5m\r", 300);
    let heard = probe.text().iter().any(|line| line.contains("^[[<0;10;5M^[[<0;10;5m"));
    println!("  the program got the click: {heard}");
    probe.keys("\x04", 300);
    probe.keys("printf '\\033[?1000l\\033[?1006l'; clear\r", 300);

    println!("a lot of output");
    let mut flood = Vec::new();
    for n in 0..400_000u32 {
        let line = format!(
            "\x1b[32m{n:>8}\x1b[0m src/\x1b[1;34mmodule_{}\x1b[0m/file_{n}.rs: \x1b[33mwarning\x1b[0m: unused variable `x`\r\n",
            n % 97
        );
        flood.extend(line.bytes());
    }
    let mut plain = Screen::new(size_of(110, 34));
    let start = Instant::now();
    plain.feed(&flood);
    let took = start.elapsed();
    let megabytes = flood.len() as f64 / 1e6;
    println!(
        "  parsing: {megabytes:.1} MB in {took:.2?}, {:.0} MB/s",
        megabytes / took.as_secs_f64()
    );
    let start = Instant::now();
    let snapshot = plain.snapshot();
    println!(
        "  snapshot of a full history: {:.1} MB in {:.1?}",
        snapshot.len() as f64 / 1e6,
        start.elapsed()
    );
    let mut frames = Vec::new();
    for chunk in flood.chunks(64 * 1024).take(400) {
        let start = Instant::now();
        probe.view.update(&mut probe.cx, |view, cx| {
            view.screen.feed(chunk);
            cx.notify();
        });
        frames.push(start.elapsed() + probe.draw());
    }
    report("64 KB of output for each frame", frames);
    probe.picture("flood.png");
    // The worst case for the drawing: every cell has its own color.
    let mut every = String::from("\x1b[H");
    for n in 0..110 * 34 {
        every.push_str(&format!("\x1b[38;5;{}m{}", 16 + n % 216, (b'a' + (n % 26) as u8) as char));
    }
    let mut frames = Vec::new();
    for n in 0..200 {
        let start = Instant::now();
        probe.view.update(&mut probe.cx, |view, cx| {
            view.screen.feed(every.as_bytes());
            // Something changes in each frame.
            view.screen.feed(format!("\x1b[1;1H{n:03}").as_bytes());
            cx.notify();
        });
        frames.push(start.elapsed() + probe.draw());
    }
    report("every cell in its own color", frames);
    probe.picture("every-cell.png");
    let _ = std::fs::remove_dir_all(&work);
}

fn size_of(columns: usize, lines: usize) -> Size {
    Size { columns, lines }
}
