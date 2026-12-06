//! macOS permission helpers for the setup checklist.

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

pub fn accessibility_granted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

pub fn screen_recording_granted() -> bool {
    scap::has_permission()
}

pub fn request_screen_recording() {
    scap::request_permission();
    open_settings("Privacy_ScreenCapture");
}

pub fn open_accessibility_settings() {
    open_settings("Privacy_Accessibility");
}

fn open_settings(pane: &str) {
    let _ = std::process::Command::new("open")
        .arg(format!("x-apple.systempreferences:com.apple.preference.security?{pane}"))
        .status();
}
