use super::keymap;
use core_graphics::{
    display::CGDisplay,
    event::{CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, ScrollEventUnit},
    event_source::{CGEventSource, CGEventSourceStateID},
    geometry::CGPoint,
};
use proto::{Button, ClientMsg};

pub struct Injector {
    flags: u64,
    pos: CGPoint,
    held: Option<Button>,
    /// Keys currently down, released if the viewer goes away mid-press.
    keys_down: Vec<u16>,
    /// For double/triple clicks: synthetic events don't get a click count from macOS.
    last_click: Option<(std::time::Instant, Button, CGPoint)>,
    clicks: i64,
    /// Fractional scroll left over from earlier small trackpad deltas.
    scroll_acc: (f32, f32),
}

fn source() -> Option<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()
}

impl Injector {
    pub fn new() -> Self {
        Self { flags: 0, pos: CGPoint::new(0.0, 0.0), held: None, keys_down: vec![], last_click: None, clicks: 1, scroll_acc: (0.0, 0.0) }
    }

    /// Let go of everything still pressed (viewer disconnected).
    pub fn release_all(&mut self) {
        if let Some(b) = self.held {
            self.handle(ClientMsg::MouseButton { button: b, down: false });
        }
        for code in std::mem::take(&mut self.keys_down) {
            self.handle(ClientMsg::Key { evdev: code, down: false });
        }
        self.keys_down.clear();
        self.flags = 0;
    }

    pub fn handle(&mut self, msg: ClientMsg) {
        match msg {
            ClientMsg::MouseMove { x, y } => {
                let b = CGDisplay::main().bounds();
                self.pos = CGPoint::new(
                    b.origin.x + (x.clamp(0.0, 1.0) as f64) * b.size.width,
                    b.origin.y + (y.clamp(0.0, 1.0) as f64) * b.size.height,
                );
                let (ty, btn) = match self.held {
                    Some(Button::Left) => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
                    Some(Button::Right) => (CGEventType::RightMouseDragged, CGMouseButton::Right),
                    Some(Button::Middle) => (CGEventType::OtherMouseDragged, CGMouseButton::Center),
                    None => (CGEventType::MouseMoved, CGMouseButton::Left),
                };
                self.post_mouse(ty, btn);
            }
            ClientMsg::MouseButton { button, down } => {
                let (ty, btn) = match (button, down) {
                    (Button::Left, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
                    (Button::Left, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
                    (Button::Right, true) => (CGEventType::RightMouseDown, CGMouseButton::Right),
                    (Button::Right, false) => (CGEventType::RightMouseUp, CGMouseButton::Right),
                    (Button::Middle, true) => (CGEventType::OtherMouseDown, CGMouseButton::Center),
                    (Button::Middle, false) => (CGEventType::OtherMouseUp, CGMouseButton::Center),
                };
                if down {
                    let now = std::time::Instant::now();
                    let again = self.last_click.is_some_and(|(t, b, p)| {
                        b == button
                            && now.duration_since(t) < std::time::Duration::from_millis(500)
                            && (p.x - self.pos.x).abs() < 6.0
                            && (p.y - self.pos.y).abs() < 6.0
                    });
                    self.clicks = if again { (self.clicks + 1).min(3) } else { 1 };
                    self.last_click = Some((now, button, self.pos));
                }
                self.held = if down { Some(button) } else { None };
                self.post_mouse(ty, btn);
            }
            ClientMsg::Scroll { dx, dy } => {
                // Keep the fractions: trackpads send many deltas below one pixel.
                self.scroll_acc.0 += dx;
                self.scroll_acc.1 += dy;
                let (ix, iy) = (self.scroll_acc.0.trunc(), self.scroll_acc.1.trunc());
                self.scroll_acc.0 -= ix;
                self.scroll_acc.1 -= iy;
                if ix == 0.0 && iy == 0.0 {
                    return;
                }
                let Some(src) = source() else { return };
                // Pixel units give smooth trackpad-style scrolling.
                if let Ok(ev) = CGEvent::new_scroll_event(src, ScrollEventUnit::PIXEL, 2, iy as i32, ix as i32, 0) {
                    ev.set_flags(CGEventFlags::from_bits_retain(self.flags));
                    ev.post(CGEventTapLocation::HID);
                }
            }
            ClientMsg::Key { evdev, down } => {
                if down {
                    if !self.keys_down.contains(&evdev) {
                        self.keys_down.push(evdev);
                    }
                } else {
                    self.keys_down.retain(|&k| k != evdev);
                }
                if let Some(bit) = keymap::modifier_flag(evdev) {
                    if down { self.flags |= bit } else { self.flags &= !bit }
                }
                let Some(vk) = keymap::evdev_to_mac(evdev) else { return };
                let Some(src) = source() else { return };
                if let Ok(ev) = CGEvent::new_keyboard_event(src, vk, down) {
                    ev.set_flags(CGEventFlags::from_bits_retain(self.flags));
                    ev.post(CGEventTapLocation::HID);
                }
            }
            ClientMsg::Settings { .. } | ClientMsg::RequestKeyframe | ClientMsg::Caps { .. } | ClientMsg::Audio(_) => {}
        }
    }

    fn post_mouse(&self, ty: CGEventType, btn: CGMouseButton) {
        let Some(src) = source() else { return };
        if let Ok(ev) = CGEvent::new_mouse_event(src, ty, self.pos, btn) {
            if !matches!(ty, CGEventType::MouseMoved) {
                ev.set_integer_value_field(core_graphics::event::EventField::MOUSE_EVENT_CLICK_STATE, self.clicks);
            }
            ev.set_flags(CGEventFlags::from_bits_retain(self.flags));
            ev.post(CGEventTapLocation::HID);
        }
    }
}
