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
}

fn source() -> Option<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()
}

impl Injector {
    pub fn new() -> Self {
        Self { flags: 0, pos: CGPoint::new(0.0, 0.0), held: None }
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
                self.held = if down { Some(button) } else { None };
                self.post_mouse(ty, btn);
            }
            ClientMsg::Scroll { dx, dy } => {
                let Some(src) = source() else { return };
                // Pixel units give smooth trackpad-style scrolling.
                if let Ok(ev) = CGEvent::new_scroll_event(
                    src,
                    ScrollEventUnit::PIXEL,
                    2,
                    dy.round() as i32,
                    dx.round() as i32,
                    0,
                ) {
                    ev.post(CGEventTapLocation::HID);
                }
            }
            ClientMsg::Key { evdev, down } => {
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
            ClientMsg::Settings { .. } | ClientMsg::RequestKeyframe => {}
        }
    }

    fn post_mouse(&self, ty: CGEventType, btn: CGMouseButton) {
        let Some(src) = source() else { return };
        if let Ok(ev) = CGEvent::new_mouse_event(src, ty, self.pos, btn) {
            ev.set_flags(CGEventFlags::from_bits_retain(self.flags));
            ev.post(CGEventTapLocation::HID);
        }
    }
}
