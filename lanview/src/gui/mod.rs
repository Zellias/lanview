#[cfg(target_os = "macos")]
mod host_panel;

use crate::viewer::ViewerPanel;
use crate::update::{self, Release};
use eframe::egui;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
enum Update {
    None,
    Available(Release),
    Installing,
    Failed(String),
}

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
    update: Arc<Mutex<Update>>,
    update_hidden: bool,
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
            update: {
                let state = Arc::new(Mutex::new(Update::None));
                let (s, ctx) = (state.clone(), cc.egui_ctx.clone());
                std::thread::spawn(move || {
                    if let Ok(Some(r)) = update::check() {
                        *s.lock().unwrap() = Update::Available(r);
                        ctx.request_repaint();
                    }
                });
                state
            },
            update_hidden: false,
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let in_session = self.viewer.in_session() && self.tab == Tab::Client;
        if !in_session && !self.update_hidden {
            let cur = self.update.lock().unwrap().clone();
            if !matches!(cur, Update::None) {
                egui::Panel::top("update").show(ui, |ui| {
                    ui.horizontal(|ui| match &cur {
                        Update::Available(r) => {
                            ui.label(format!("LanView {} is available.", r.version));
                            if ui.button("Update now").clicked() {
                                *self.update.lock().unwrap() = Update::Installing;
                                let (s, r, ctx) = (self.update.clone(), r.clone(), ui.ctx().clone());
                                std::thread::spawn(move || {
                                    if let Err(e) = update::install(&r) {
                                        *s.lock().unwrap() = Update::Failed(format!("{e:#}"));
                                        ctx.request_repaint();
                                    }
                                });
                            }
                            if ui.button("Later").clicked() {
                                self.update_hidden = true;
                            }
                        }
                        Update::Installing => {
                            ui.spinner();
                            ui.label("Downloading and installing the update… (enter your password if asked)");
                        }
                        Update::Failed(e) => {
                            ui.colored_label(egui::Color32::from_rgb(220, 140, 40), format!("Update failed: {e}"));
                            if ui.button("Hide").clicked() {
                                self.update_hidden = true;
                            }
                        }
                        Update::None => {}
                    });
                });
            }
        }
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
