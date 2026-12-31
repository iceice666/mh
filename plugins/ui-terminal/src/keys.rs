//! What the keys and the mouse say to the program in the terminal, as bytes.

use gpui::{Keystroke, Modifiers};
use term_screen::alacritty::term::TermMode;

const ESCAPE: u8 = 0x1b;

/// The number that xterm puts into a sequence for the modifiers of a key.
fn modifier_code(modifiers: &Modifiers) -> u8 {
    1 + modifiers.shift as u8 + 2 * modifiers.alt as u8 + 4 * modifiers.control as u8
}

/// A key that moves the cursor: the letter at the end of its sequence.
fn cursor_key(name: &str) -> Option<char> {
    Some(match name {
        "up" => 'A',
        "down" => 'B',
        "right" => 'C',
        "left" => 'D',
        "home" => 'H',
        "end" => 'F',
        _ => return None,
    })
}

/// A key with a number in its sequence, like `ESC [ 5 ~`.
fn numbered_key(name: &str) -> Option<u8> {
    Some(match name {
        "insert" => 2,
        "delete" => 3,
        "pageup" => 5,
        "pagedown" => 6,
        "f5" => 15,
        "f6" => 17,
        "f7" => 18,
        "f8" => 19,
        "f9" => 20,
        "f10" => 21,
        "f11" => 23,
        "f12" => 24,
        _ => return None,
    })
}

/// The byte that Control makes of a key.
fn control_byte(name: &str) -> Option<u8> {
    let mut chars = name.chars();
    let (first, rest) = (chars.next()?, chars.next());
    match (first, rest) {
        ('a'..='z', None) => Some(first as u8 - b'a' + 1),
        ('@' | '2', None) => Some(0),
        ('[', None) => Some(ESCAPE),
        ('\\', None) => Some(0x1c),
        (']', None) => Some(0x1d),
        ('^' | '6', None) => Some(0x1e),
        ('_' | '-' | '/', None) => Some(0x1f),
        ('?', None) => Some(0x7f),
        _ if name == "space" => Some(0),
        _ => None,
    }
}

/// The bytes for a key that is not plain text. `None` leaves the key to the text
/// input of the window, which an input method also uses: a key must not arrive twice.
pub fn bytes(key: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let modifiers = &key.modifiers;
    // These belong to the window and to the system.
    if modifiers.platform {
        return None;
    }
    let name = key.key.as_str();
    let code = modifier_code(modifiers);
    if let Some(end) = cursor_key(name) {
        let text = match (code, mode.contains(TermMode::APP_CURSOR)) {
            (1, true) => format!("\x1bO{end}"),
            (1, false) => format!("\x1b[{end}"),
            _ => format!("\x1b[1;{code}{end}"),
        };
        return Some(text.into_bytes());
    }
    if let Some(number) = numbered_key(name) {
        let text = match code {
            1 => format!("\x1b[{number}~"),
            _ => format!("\x1b[{number};{code}~"),
        };
        return Some(text.into_bytes());
    }
    let function = match name {
        "f1" => Some('P'),
        "f2" => Some('Q'),
        "f3" => Some('R'),
        "f4" => Some('S'),
        _ => None,
    };
    if let Some(end) = function {
        let text = match code {
            1 => format!("\x1bO{end}"),
            _ => format!("\x1b[1;{code}{end}"),
        };
        return Some(text.into_bytes());
    }
    let plain: Option<Vec<u8>> = match name {
        "enter" => Some(vec![b'\r']),
        "escape" => Some(vec![ESCAPE]),
        "tab" if modifiers.shift => Some(b"\x1b[Z".to_vec()),
        "tab" => Some(vec![b'\t']),
        "backspace" if modifiers.control => Some(vec![0x08]),
        "backspace" => Some(vec![0x7f]),
        _ => None,
    };
    let typed = match plain {
        Some(bytes) => bytes,
        None if modifiers.control => vec![control_byte(name)?],
        None if modifiers.alt => {
            // The key itself, and not the sign that the system makes of it with Alt.
            let text = match name {
                "space" => " ".to_string(),
                name if modifiers.shift => name.to_uppercase(),
                name => name.to_string(),
            };
            if text.chars().count() != 1 {
                return None;
            }
            text.into_bytes()
        }
        None => return None,
    };
    // A program reads Alt as an escape before the key.
    let mut bytes = Vec::with_capacity(typed.len() + 1);
    if modifiers.alt {
        bytes.push(ESCAPE);
    }
    bytes.extend(typed);
    Some(bytes)
}

/// A text from the clipboard, as the program wants it.
pub fn paste(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        // An escape in the text could end the paste early and run what follows.
        let text = text.replace('\x1b', "");
        return format!("\x1b[200~{text}\x1b[201~").into_bytes();
    }
    // Enter is a carriage return for a program that reads keys.
    text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
}

/// What the mouse did, for a report to the program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mouse {
    /// The left, the middle or the right button: 0, 1 or 2.
    Press(u8),
    Release(u8),
    /// It moved while this button was down.
    Drag(u8),
    WheelUp,
    WheelDown,
}

/// A report of the mouse in the SGR form. The cell counts from 0.
pub fn mouse(what: Mouse, modifiers: &Modifiers, column: usize, line: usize) -> Vec<u8> {
    let (button, end) = match what {
        Mouse::Press(button) => (button, 'M'),
        Mouse::Release(button) => (button, 'm'),
        Mouse::Drag(button) => (button + 32, 'M'),
        Mouse::WheelUp => (64, 'M'),
        Mouse::WheelDown => (65, 'M'),
    };
    let held = 4 * modifiers.shift as u8 + 8 * modifiers.alt as u8 + 16 * modifiers.control as u8;
    let code = button + held;
    format!("\x1b[<{code};{};{}{end}", column + 1, line + 1).into_bytes()
}

/// Whether the program asked for the mouse in a form that this terminal can send.
pub fn wants_mouse(mode: TermMode) -> bool {
    mode.intersects(TermMode::MOUSE_MODE) && mode.contains(TermMode::SGR_MOUSE)
}

/// Whether the program also wants to hear how the mouse moves with a button down.
pub fn wants_drags(mode: TermMode) -> bool {
    wants_mouse(mode) && mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION)
}

/// The keys that a program on the other screen gets for the wheel, as xterm does it:
/// `less` and `man` scroll with them.
pub fn wheel_as_arrows(lines: i32, mode: TermMode) -> Vec<u8> {
    let key = match (lines > 0, mode.contains(TermMode::APP_CURSOR)) {
        (true, true) => "\x1bOA",
        (true, false) => "\x1b[A",
        (false, true) => "\x1bOB",
        (false, false) => "\x1b[B",
    };
    key.repeat(lines.unsigned_abs() as usize).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(keys: &'static str, mode: TermMode) -> Option<String> {
        let key = Keystroke::parse(keys).unwrap();
        bytes(&key, mode).map(|bytes| String::from_utf8(bytes).unwrap())
    }

    fn plain(keys: &'static str) -> Option<String> {
        typed(keys, TermMode::NONE)
    }

    #[test]
    fn the_keys_that_are_not_text() {
        assert_eq!(plain("enter").as_deref(), Some("\r"));
        assert_eq!(plain("backspace").as_deref(), Some("\x7f"));
        assert_eq!(plain("tab").as_deref(), Some("\t"));
        assert_eq!(plain("shift-tab").as_deref(), Some("\x1b[Z"));
        assert_eq!(plain("escape").as_deref(), Some("\x1b"));
        assert_eq!(plain("delete").as_deref(), Some("\x1b[3~"));
        assert_eq!(plain("pageup").as_deref(), Some("\x1b[5~"));
        assert_eq!(plain("pagedown").as_deref(), Some("\x1b[6~"));
        assert_eq!(plain("home").as_deref(), Some("\x1b[H"));
        assert_eq!(plain("end").as_deref(), Some("\x1b[F"));
        assert_eq!(plain("f1").as_deref(), Some("\x1bOP"));
        assert_eq!(plain("f5").as_deref(), Some("\x1b[15~"));
        assert_eq!(plain("shift-f5").as_deref(), Some("\x1b[15;2~"));
    }

    #[test]
    fn text_is_left_to_the_text_input() {
        for keys in ["a", "shift-a", "space", "$", "-", "é", "shift-space"] {
            assert_eq!(plain(keys), None, "{keys}");
        }
        // The shortcuts of the window.
        assert_eq!(plain("cmd-c"), None);
        assert_eq!(plain("cmd-enter"), None);
        // A key without a name, which a test of the window sends around a text.
        let nothing = Keystroke {
            modifiers: Modifiers::none(),
            key: String::new(),
            key_char: None,
        };
        assert_eq!(bytes(&nothing, TermMode::NONE), None);
    }

    #[test]
    fn the_arrows_follow_the_mode_of_the_program() {
        assert_eq!(plain("up").as_deref(), Some("\x1b[A"));
        assert_eq!(plain("left").as_deref(), Some("\x1b[D"));
        let app = TermMode::APP_CURSOR;
        assert_eq!(typed("up", app).as_deref(), Some("\x1bOA"));
        assert_eq!(typed("down", app).as_deref(), Some("\x1bOB"));
        assert_eq!(typed("right", app).as_deref(), Some("\x1bOC"));
        assert_eq!(typed("home", app).as_deref(), Some("\x1bOH"));
        // With a modifier there is one form only.
        assert_eq!(typed("ctrl-right", app).as_deref(), Some("\x1b[1;5C"));
        assert_eq!(plain("alt-left").as_deref(), Some("\x1b[1;3D"));
        assert_eq!(plain("shift-up").as_deref(), Some("\x1b[1;2A"));
    }

    #[test]
    fn control_and_alt() {
        assert_eq!(plain("ctrl-c").as_deref(), Some("\x03"));
        assert_eq!(plain("ctrl-d").as_deref(), Some("\x04"));
        assert_eq!(plain("ctrl-z").as_deref(), Some("\x1a"));
        assert_eq!(plain("ctrl-a").as_deref(), Some("\x01"));
        assert_eq!(plain("ctrl-[").as_deref(), Some("\x1b"));
        assert_eq!(plain("ctrl-\\").as_deref(), Some("\x1c"));
        assert_eq!(plain("ctrl-space").as_deref(), Some("\0"));
        assert_eq!(plain("ctrl-backspace").as_deref(), Some("\x08"));
        assert_eq!(plain("ctrl-1"), None);
        assert_eq!(plain("alt-b").as_deref(), Some("\x1bb"));
        assert_eq!(plain("alt-shift-b").as_deref(), Some("\x1bB"));
        assert_eq!(plain("alt-.").as_deref(), Some("\x1b."));
        assert_eq!(plain("alt-space").as_deref(), Some("\x1b "));
        assert_eq!(plain("alt-backspace").as_deref(), Some("\x1b\x7f"));
        assert_eq!(plain("alt-enter").as_deref(), Some("\x1b\r"));
        assert_eq!(plain("ctrl-alt-c").as_deref(), Some("\x1b\x03"));
    }

    #[test]
    fn a_paste() {
        let text = "one\ntwo\r\nthree";
        assert_eq!(paste(text, TermMode::NONE), b"one\rtwo\rthree");
        let bracketed = paste("a\x1b[201~b\n", TermMode::BRACKETED_PASTE);
        assert_eq!(bracketed, b"\x1b[200~a[201~b\n\x1b[201~");
    }

    #[test]
    fn the_reports_of_the_mouse() {
        let none = Modifiers::none();
        // The same click as in the probe: column 10, line 5, counted from 1.
        assert_eq!(mouse(Mouse::Press(0), &none, 9, 4), b"\x1b[<0;10;5M");
        assert_eq!(mouse(Mouse::Release(0), &none, 9, 4), b"\x1b[<0;10;5m");
        assert_eq!(mouse(Mouse::Press(2), &none, 0, 0), b"\x1b[<2;1;1M");
        assert_eq!(mouse(Mouse::Drag(0), &none, 1, 2), b"\x1b[<32;2;3M");
        assert_eq!(mouse(Mouse::WheelUp, &none, 0, 0), b"\x1b[<64;1;1M");
        assert_eq!(mouse(Mouse::WheelDown, &none, 0, 0), b"\x1b[<65;1;1M");
        let held = Modifiers {
            shift: true,
            control: true,
            ..Modifiers::none()
        };
        assert_eq!(mouse(Mouse::Press(0), &held, 0, 0), b"\x1b[<20;1;1M");
    }

    #[test]
    fn who_gets_the_mouse() {
        let clicks = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        assert!(wants_mouse(clicks) && !wants_drags(clicks));
        assert!(wants_drags(clicks | TermMode::MOUSE_DRAG));
        // Only the old form: this terminal cannot send it.
        assert!(!wants_mouse(TermMode::MOUSE_REPORT_CLICK));
        assert!(!wants_mouse(TermMode::SGR_MOUSE));
        assert_eq!(wheel_as_arrows(2, TermMode::NONE), b"\x1b[A\x1b[A");
        assert_eq!(wheel_as_arrows(-1, TermMode::APP_CURSOR), b"\x1bOB");
    }
}
