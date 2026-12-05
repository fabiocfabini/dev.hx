//! Helix key events → xterm input sequences.

pub const SHIFT: u8 = 1;
pub const CTRL: u8 = 2;
pub const ALT: u8 = 4;

/// xterm modifier parameter: 1 + shift + 2*alt + 4*ctrl.
fn param(mods: u8) -> u8 {
    1 + (mods & SHIFT != 0) as u8 + 2 * (mods & ALT != 0) as u8 + 4 * (mods & CTRL != 0) as u8
}

fn csi_letter(letter: char, mods: u8, app: bool) -> Vec<u8> {
    if mods & (SHIFT | ALT | CTRL) == 0 {
        let intro = if app { "\x1bO" } else { "\x1b[" };
        format!("{intro}{letter}").into_bytes()
    } else {
        format!("\x1b[1;{}{letter}", param(mods)).into_bytes()
    }
}

fn csi_tilde(n: u8, mods: u8) -> Vec<u8> {
    if mods & (SHIFT | ALT | CTRL) == 0 {
        format!("\x1b[{n}~").into_bytes()
    } else {
        format!("\x1b[{n};{}~", param(mods)).into_bytes()
    }
}

fn alt(mods: u8, mut bytes: Vec<u8>) -> Vec<u8> {
    if mods & ALT != 0 {
        bytes.insert(0, 0x1b);
    }
    bytes
}

/// `name` is "char" (with `ch`), a key name ("enter", "left", "page-up",
/// ...), or "f1".."f12". `app_cursor` is DECCKM (application cursor keys).
pub fn encode(name: &str, ch: Option<char>, mods: u8, app_cursor: bool) -> Vec<u8> {
    match name {
        "char" => {
            let Some(c) = ch else { return Vec::new() };
            if mods & CTRL != 0 {
                let b = match c.to_ascii_lowercase() {
                    l @ 'a'..='z' => Some(l as u8 - b'a' + 1),
                    ' ' | '@' | '2' => Some(0),
                    '[' | '3' => Some(0x1b),
                    '\\' | '4' => Some(0x1c),
                    ']' | '5' => Some(0x1d),
                    '^' | '6' => Some(0x1e),
                    '_' | '-' | '7' => Some(0x1f),
                    '?' | '8' => Some(0x7f),
                    _ => None,
                };
                if let Some(b) = b {
                    return alt(mods, vec![b]);
                }
            }
            let mut buf = [0u8; 4];
            alt(mods, c.encode_utf8(&mut buf).as_bytes().to_vec())
        }
        "enter" => alt(mods, b"\r".to_vec()),
        "tab" if mods & SHIFT != 0 => b"\x1b[Z".to_vec(),
        "tab" => alt(mods, b"\t".to_vec()),
        "backspace" if mods & CTRL != 0 => alt(mods, vec![0x08]),
        "backspace" => alt(mods, vec![0x7f]),
        "escape" => alt(mods, vec![0x1b]),
        "up" => csi_letter('A', mods, app_cursor),
        "down" => csi_letter('B', mods, app_cursor),
        "right" => csi_letter('C', mods, app_cursor),
        "left" => csi_letter('D', mods, app_cursor),
        "home" => csi_letter('H', mods, app_cursor),
        "end" => csi_letter('F', mods, app_cursor),
        "insert" => csi_tilde(2, mods),
        "delete" => csi_tilde(3, mods),
        "page-up" => csi_tilde(5, mods),
        "page-down" => csi_tilde(6, mods),
        f if f.starts_with('f') => match f[1..].parse::<u8>() {
            Ok(n @ 1..=4) => {
                let letter = (b'P' + n - 1) as char;
                if mods & (SHIFT | ALT | CTRL) == 0 {
                    format!("\x1bO{letter}").into_bytes()
                } else {
                    format!("\x1b[1;{}{letter}", param(mods)).into_bytes()
                }
            }
            Ok(n @ 5..=12) => {
                let code = [15, 17, 18, 19, 20, 21, 23, 24][(n - 5) as usize];
                csi_tilde(code, mods)
            }
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str, ch: Option<char>, mods: u8) -> Vec<u8> {
        encode(name, ch, mods, false)
    }

    #[test]
    fn chars_and_control() {
        assert_eq!(e("char", Some('x'), 0), b"x");
        assert_eq!(e("char", Some('é'), 0), "é".as_bytes());
        assert_eq!(e("char", Some('w'), CTRL), [0x17]);
        assert_eq!(e("char", Some('c'), CTRL), [0x03]);
        assert_eq!(e("char", Some(' '), CTRL), [0x00]);
        assert_eq!(e("char", Some('x'), ALT), b"\x1bx");
        assert_eq!(e("char", Some('w'), CTRL | ALT), [0x1b, 0x17]);
    }

    #[test]
    fn special_keys() {
        assert_eq!(e("enter", None, 0), b"\r");
        assert_eq!(e("tab", None, SHIFT), b"\x1b[Z");
        assert_eq!(e("backspace", None, 0), [0x7f]);
        assert_eq!(e("escape", None, 0), [0x1b]);
        assert_eq!(e("up", None, 0), b"\x1b[A");
        assert_eq!(encode("up", None, 0, true), b"\x1bOA");
        assert_eq!(e("left", None, CTRL), b"\x1b[1;5D");
        assert_eq!(e("page-up", None, 0), b"\x1b[5~");
        assert_eq!(e("delete", None, SHIFT), b"\x1b[3;2~");
        assert_eq!(e("f1", None, 0), b"\x1bOP");
        assert_eq!(e("f5", None, 0), b"\x1b[15~");
        assert_eq!(e("f12", None, CTRL), b"\x1b[24;5~");
        assert!(e("caps-lock", None, 0).is_empty());
    }
}
