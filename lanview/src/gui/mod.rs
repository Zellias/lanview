#[cfg(target_os = "macos")]
mod host_panel;

use crate::viewer::ViewerPanel;
use eframe::egui;

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    #[cfg(target_os = "macos")]
    Server,
    Client,
}

struct App {
    tab: Tab,
    #[cfg(target_os = "macos")]
    host: host_panel::HostPanel,
    viewer: ViewerPanel,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut style = (*cc.egui_ctx.global_style()).clone();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        cc.egui_ctx.set_global_style(style);
        Self {
            // On the Mac the first thing you see is the server checklist; elsewhere the connect screen.
            #[cfg(target_os = "macos")]
            tab: Tab::Server,
            #[cfg(not(target_os = "macos"))]
            tab: Tab::Client,
            #[cfg(target_os = "macos")]
            host: host_panel::HostPanel::new(&cc.egui_ctx),
            viewer: ViewerPanel::new(&cc.egui_ctx),
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let in_session = self.viewer.in_session() && self.tab == Tab::Client;
        if !in_session {
            egui::Panel::top("tabs").show(ui, |ui| {
                ui.horizontal(|ui| {
                    #[cfg(target_os = "macos")]
                    ui.selectable_value(&mut self.tab, Tab::Server, "This Mac (server)");
                    ui.selectable_value(&mut self.tab, Tab::Client, "Connect to another computer");
                });
            });
        }
        let frame = if in_session { egui::Frame::NONE } else { egui::Frame::central_panel(ui.style()) };
        egui::CentralPanel::default().frame(frame).show(ui, |ui| match self.tab {
            #[cfg(target_os = "macos")]
            Tab::Server => self.host.ui(ui),
            Tab::Client => self.viewer.ui(ui),
        });
    }
}

pub fn run() -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([860.0, 620.0])
            .with_min_inner_size([560.0, 420.0])
            .with_title("LanView"),
        ..Default::default()
    };
    eframe::run_native("LanView", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
        .map_err(|e| anyhow::anyhow!("{e}"))
}
