//! egui key -> Linux evdev keycode (what the host expects), plus modifier codes.
use eframe::egui::Key as K;

pub const EV_SHIFT: u16 = 42;
pub const EV_CTRL: u16 = 29;
pub const EV_ALT: u16 = 56;
pub const EV_CMD: u16 = 125;

pub fn to_evdev(k: K) -> Option<u16> {
    Some(match k {
        K::Escape => 1,
        K::Num1 => 2, K::Num2 => 3, K::Num3 => 4, K::Num4 => 5, K::Num5 => 6,
        K::Num6 => 7, K::Num7 => 8, K::Num8 => 9, K::Num9 => 10, K::Num0 => 11,
        K::Minus => 12, K::Equals => 13, K::Backspace => 14, K::Tab => 15,
        K::Q => 16, K::W => 17, K::E => 18, K::R => 19, K::T => 20,
        K::Y => 21, K::U => 22, K::I => 23, K::O => 24, K::P => 25,
        K::OpenBracket => 26, K::CloseBracket => 27, K::Enter => 28,
        K::A => 30, K::S => 31, K::D => 32, K::F => 33, K::G => 34,
        K::H => 35, K::J => 36, K::K => 37, K::L => 38,
        K::Semicolon => 39, K::Quote => 40, K::Backtick => 41, K::Backslash => 43,
        K::Z => 44, K::X => 45, K::C => 46, K::V => 47, K::B => 48,
        K::N => 49, K::M => 50, K::Comma => 51, K::Period => 52, K::Slash => 53,
        K::Space => 57,
        K::F1 => 59, K::F2 => 60, K::F3 => 61, K::F4 => 62, K::F5 => 63,
        K::F6 => 64, K::F7 => 65, K::F8 => 66, K::F9 => 67, K::F10 => 68,
        K::F11 => 87, K::F12 => 88,
        K::Home => 102, K::ArrowUp => 103, K::PageUp => 104,
        K::ArrowLeft => 105, K::ArrowRight => 106, K::End => 107, K::ArrowDown => 108,
        K::PageDown => 109, K::Delete => 111,
        _ => return None,
    })
}
