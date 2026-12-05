//! xterm mouse reports for the embedded terminal.

use vt100::{MouseProtocolEncoding as Enc, MouseProtocolMode as Mode};

/// Encode a Helix mouse event (`event-mouse-kind`: 0-2 down L/R/M, 3-5 up,
/// 6-8 drag, 9 moved, 10/11 scroll down/up, 12/13 scroll left/right) at a
/// 0-based cell, honouring the mode the inner program asked for. Empty when
/// the program doesn't want this event.
pub fn encode(kind: u8, row: u16, col: u16, mods: u8, mode: Mode, enc: Enc) -> Vec<u8> {
    // (button code, is release)
    let (mut code, release, wanted) = match kind {
        0..=2 => (button(kind), false, mode != Mode::None),
        3..=5 => (
            button(kind - 3),
            true,
            !matches!(mode, Mode::None | Mode::Press),
        ),
        6..=8 => (
            button(kind - 6) + 32,
            false,
            matches!(mode, Mode::ButtonMotion | Mode::AnyMotion),
        ),
        9 => (35, false, mode == Mode::AnyMotion),
        10 => (65, false, mode != Mode::None),
        11 => (64, false, mode != Mode::None),
        12 => (66, false, mode != Mode::None),
        13 => (67, false, mode != Mode::None),
        _ => return Vec::new(),
    };
    if !wanted {
        return Vec::new();
    }
    // Helix KeyModifiers: shift 1, ctrl 2, alt 4 -> xterm: shift 4, meta 8, ctrl 16
    if mods & 1 != 0 {
        code += 4;
    }
    if mods & 4 != 0 {
        code += 8;
    }
    if mods & 2 != 0 {
        code += 16;
    }
    match enc {
        Enc::Sgr => format!(
            "\x1b[<{};{};{}{}",
            code,
            col as u32 + 1,
            row as u32 + 1,
            if release { 'm' } else { 'M' }
        )
        .into_bytes(),
        _ => {
            // Legacy: a release has no button identity.
            let b = if release { 3 + (code & !3) } else { code };
            let clamp = |v: u32| (v.min(223) + 32) as u8;
            vec![
                0x1b,
                b'[',
                b'M',
                b + 32,
                clamp(col as u32 + 1),
                clamp(row as u32 + 1),
            ]
        }
    }
}

fn button(n: u8) -> u8 {
    // Helix order left, right, middle -> xterm left 0, middle 1, right 2
    match n {
        0 => 0,
        1 => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sgr_press_release_scroll() {
        let m = Mode::PressRelease;
        assert_eq!(encode(0, 4, 9, 0, m, Enc::Sgr), b"\x1b[<0;10;5M");
        assert_eq!(encode(3, 4, 9, 0, m, Enc::Sgr), b"\x1b[<0;10;5m");
        assert_eq!(encode(1, 0, 0, 0, m, Enc::Sgr), b"\x1b[<2;1;1M");
        assert_eq!(encode(11, 0, 0, 0, m, Enc::Sgr), b"\x1b[<64;1;1M");
        assert_eq!(encode(10, 0, 0, 2, m, Enc::Sgr), b"\x1b[<81;1;1M");
    }

    #[test]
    fn mode_filters_events() {
        assert!(encode(0, 0, 0, 0, Mode::None, Enc::Sgr).is_empty());
        assert!(encode(3, 0, 0, 0, Mode::Press, Enc::Sgr).is_empty());
        assert!(encode(6, 0, 0, 0, Mode::PressRelease, Enc::Sgr).is_empty());
        assert_eq!(
            encode(6, 1, 1, 0, Mode::ButtonMotion, Enc::Sgr),
            b"\x1b[<32;2;2M"
        );
        assert!(encode(9, 0, 0, 0, Mode::ButtonMotion, Enc::Sgr).is_empty());
        assert_eq!(
            encode(9, 0, 0, 0, Mode::AnyMotion, Enc::Sgr),
            b"\x1b[<35;1;1M"
        );
    }

    #[test]
    fn legacy_encoding() {
        let m = Mode::PressRelease;
        assert_eq!(
            encode(0, 0, 0, 0, m, Enc::Default),
            vec![0x1b, b'[', b'M', 32, 33, 33]
        );
        assert_eq!(
            encode(3, 0, 0, 0, m, Enc::Default),
            vec![0x1b, b'[', b'M', 35, 33, 33]
        );
    }
}
