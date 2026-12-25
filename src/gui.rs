use std::time::Duration;

use eframe::egui::{self, Color32, RichText};
use tokio::sync::{mpsc, watch};

use crate::amp::AmpCommand;
use crate::band;
use crate::config::{Config, ThemeChoice};
use crate::discover::{self, PortInfo, RigModel};
use crate::rigctld::RigCommand;
use crate::state::{AmpLink, RigTest, Shared, TunerLink, TunerStatus};
use crate::tuner::TunerCommand;

pub struct App {
    _runtime: tokio::runtime::Runtime,
    shared: Shared,
    config: Config,
    /// Rig settings being edited; applied with "Apply & restart".
    rig_draft: crate::config::RigctldConfig,
    rig_cmds: mpsc::UnboundedSender<RigCommand>,
    amp_cmds: mpsc::UnboundedSender<AmpCommand>,
    tuner_cmds: mpsc::UnboundedSender<TunerCommand>,
    report_ptt: watch::Sender<bool>,
    /// Hamlib rig models from `rigctld -l` (loaded in the background).
    models: Vec<RigModel>,
    models_error: Option<String>,
    models_rx: Option<std::sync::mpsc::Receiver<Result<Vec<RigModel>, String>>>,
    model_filter: String,
    ports: Vec<PortInfo>,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        runtime: tokio::runtime::Runtime,
        shared: Shared,
        config: Config,
        rig_cmds: mpsc::UnboundedSender<RigCommand>,
        amp_cmds: mpsc::UnboundedSender<AmpCommand>,
        tuner_cmds: mpsc::UnboundedSender<TunerCommand>,
        report_ptt: watch::Sender<bool>,
    ) -> Self {
        apply_theme(&cc.egui_ctx, config.theme);
        let mut app = Self {
            _runtime: runtime,
            shared,
            rig_draft: config.rigctld.clone(),
            config,
            rig_cmds,
            amp_cmds,
            tuner_cmds,
            report_ptt,
            models: Vec::new(),
            models_error: None,
            models_rx: None,
            model_filter: String::new(),
            ports: discover::list_serial_ports(),
        };
        app.load_models(cc.egui_ctx.clone());
        app
    }

    /// Runs `rigctld -l` on a thread so a slow or missing rigctld never blocks the UI.
    fn load_models(&mut self, ctx: egui::Context) {
        let path = self.rig_draft.path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.models_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(discover::list_rig_models(&path).map_err(|e| format!("{e:#}")));
            ctx.request_repaint();
        });
    }

    fn poll_models(&mut self) {
        let Some(rx) = &self.models_rx else { return };
        if let Ok(result) = rx.try_recv() {
            self.models_rx = None;
            match result {
                Ok(m) => {
                    self.models = m;
                    self.models_error = None;
                }
                Err(e) => {
                    self.models.clear();
                    self.models_error = Some(e);
                }
            }
        }
    }

    fn save(&self) {
        if let Err(e) = self.config.save() {
            self.shared.log(format!("could not save settings: {e:#}"));
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("GPA100 Server");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let before = self.config.theme;
                ui.selectable_value(&mut self.config.theme, ThemeChoice::Dark, "Dark");
                ui.selectable_value(&mut self.config.theme, ThemeChoice::Light, "Light");
                ui.selectable_value(&mut self.config.theme, ThemeChoice::System, "System");
                ui.label("Theme:");
                if self.config.theme != before {
                    apply_theme(ui.ctx(), self.config.theme);
                    self.save();
                }
            });
        });
    }

    fn frequency_panel(&self, ui: &mut egui::Ui) {
        let s = self.shared.lock();
        ui.vertical_centered(|ui| match s.rig.freq_hz {
            Some(hz) => {
                ui.label(RichText::new(format!("{} MHz", band::format_hz(hz))).size(40.0).monospace().strong());
                match band::band_for(hz) {
                    Some(b) => ui.label(RichText::new(b.name).size(22.0).strong()),
                    None => ui.label(RichText::new("outside amateur bands").size(18.0).color(warn_color(ui))),
                };
                if s.rig.ptt {
                    ui.label(RichText::new("TX").size(18.0).strong().color(Color32::RED));
                }
            }
            None => {
                ui.label(RichText::new("---.---.--- MHz").size(40.0).monospace().weak());
            }
        });
    }

    fn rig_section(&mut self, ui: &mut egui::Ui) {
        let (running, connected, rig_test) = {
            let s = self.shared.lock();
            (s.rigctld_running, s.rig.connected, s.rig_test.clone())
        };
        ui.horizontal(|ui| {
            ui.strong("Radio (Hamlib rigctld)");
            if self.config.rigctld.manage {
                indicator(ui, running, "rigctld running", "rigctld stopped");
            }
            indicator(ui, connected, "polling", "not connected");
        });

        let mut reload_models = false;
        egui::CollapsingHeader::new("rigctld settings").default_open(false).show(ui, |ui| {
            let d = &mut self.rig_draft;
            let models = &self.models;
            let models_error = &self.models_error;
            let model_filter = &mut self.model_filter;
            let ports = &mut self.ports;
            ui.checkbox(&mut d.manage, "Start rigctld myself (it owns the radio's serial port)");
            egui::Grid::new("rig_grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.add_enabled_ui(d.manage, |ui| ui.label("rigctld path"));
                ui.add_enabled(d.manage, egui::TextEdit::singleline(&mut d.path));
                ui.end_row();
                ui.add_enabled_ui(d.manage, |ui| ui.label("Rig model"));
                ui.add_enabled_ui(d.manage, |ui| {
                    ui.horizontal(|ui| {
                        if models.is_empty() {
                            // List unavailable: fall back to typing the number.
                            ui.add(egui::DragValue::new(&mut d.model).range(1..=99_999));
                        } else {
                            let selected = models
                                .iter()
                                .find(|m| m.id == d.model)
                                .map(|m| m.label())
                                .unwrap_or_else(|| format!("model {}", d.model));
                            let needle = model_filter.to_lowercase();
                            egui::ComboBox::from_id_salt("model")
                                .width(240.0)
                                .height(400.0)
                                .selected_text(selected)
                                .show_ui(ui, |ui| {
                                    for m in models
                                        .iter()
                                        .filter(|m| needle.is_empty() || m.label().to_lowercase().contains(&needle))
                                    {
                                        ui.selectable_value(&mut d.model, m.id, m.label());
                                    }
                                });
                            ui.add(
                                egui::TextEdit::singleline(model_filter)
                                    .hint_text("filter, e.g. KX3")
                                    .desired_width(90.0),
                            );
                        }
                        if ui.button("⟳").on_hover_text("Reload the list from rigctld -l").clicked() {
                            reload_models = true;
                        }
                    });
                });
                ui.end_row();
                if let Some(e) = models_error {
                    ui.label("");
                    ui.label(RichText::new(e.as_str()).color(warn_color(ui)));
                    ui.end_row();
                }
                ui.add_enabled_ui(d.manage, |ui| ui.label("Serial port"));
                ui.add_enabled_ui(d.manage, |ui| {
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("port")
                            .width(240.0)
                            .selected_text(d.serial_port.as_str())
                            .show_ui(ui, |ui| {
                                if ports.is_empty() {
                                    ui.label("no serial ports found");
                                }
                                for p in ports.iter() {
                                    let text = if p.description.is_empty() {
                                        p.name.clone()
                                    } else {
                                        format!("{}  ({})", p.name, p.description)
                                    };
                                    ui.selectable_value(&mut d.serial_port, p.name.clone(), text);
                                }
                            });
                        ui.add(egui::TextEdit::singleline(&mut d.serial_port).desired_width(90.0))
                            .on_hover_text("Or type a port name");
                        if ui.button("⟳").on_hover_text("Rescan serial ports").clicked() {
                            *ports = discover::list_serial_ports();
                        }
                    });
                });
                ui.end_row();
                ui.add_enabled_ui(d.manage, |ui| ui.label("Baud"));
                ui.add_enabled_ui(d.manage, |ui| {
                    egui::ComboBox::from_id_salt("baud")
                        .selected_text(d.baud.to_string())
                        .show_ui(ui, |ui| {
                            for b in [4_800, 9_600, 19_200, 38_400, 57_600, 115_200] {
                                ui.selectable_value(&mut d.baud, b, b.to_string());
                            }
                        });
                });
                ui.end_row();
                ui.label("");
                ui.add_enabled_ui(d.manage, |ui| {
                    ui.checkbox(&mut d.no_handshake, "USB-serial cable (no handshake)").on_hover_text(format!(
                        "For cables and radios without RTS/CTS lines, such as CH340 leads\n\
                         (FX4CR and other Kenwood-style radios). Turns off Hamlib's handshake\n\
                         and holds RTS and DTR low, by adding\n{}",
                        crate::config::NO_HANDSHAKE_CONF
                    ));
                });
                ui.end_row();
                let port_desc = ports
                    .iter()
                    .find(|p| p.name == d.serial_port)
                    .map(|p| p.description.as_str())
                    .unwrap_or_default();
                if d.manage && !d.no_handshake && is_basic_usb_serial(port_desc) {
                    ui.label("");
                    ui.label(
                        RichText::new(format!(
                            "{} is a {port_desc} adapter. If the radio doesn't answer, tick the box above or press Test connection.",
                            d.serial_port
                        ))
                        .weak(),
                    );
                    ui.end_row();
                }
                ui.add_enabled_ui(d.manage, |ui| ui.label("Extra arguments"));
                ui.add_enabled(d.manage, egui::TextEdit::singleline(&mut d.extra_args).hint_text("e.g. --set-conf=dtr_state=OFF"));
                ui.end_row();
                ui.label("TCP host");
                ui.text_edit_singleline(&mut d.host);
                ui.end_row();
                ui.label("TCP port");
                ui.add(egui::DragValue::new(&mut d.port));
                ui.end_row();
                ui.label("Poll interval (ms)");
                ui.add(egui::DragValue::new(&mut d.poll_ms).range(50..=5_000));
                ui.end_row();
            });
            ui.horizontal(|ui| {
                if ui.button("Apply & restart").clicked() {
                    reload_models |= self.rig_draft.path != self.config.rigctld.path;
                    self.config.rigctld = self.rig_draft.clone();
                    self.save();
                    let _ = self.rig_cmds.send(RigCommand::Restart(self.config.rigctld.clone()));
                }
                if ui.button("Stop").clicked() {
                    let _ = self.rig_cmds.send(RigCommand::Stop);
                }
                let can_test = self.rig_draft.manage
                    && !self.rig_draft.serial_port.trim().is_empty()
                    && rig_test != RigTest::Running;
                if ui
                    .add_enabled(can_test, egui::Button::new("Test connection"))
                    .on_hover_text(
                        "Stops rigctld, asks the radio for its frequency with the settings above\n\
                         (and again with handshake off if that fails), then starts rigctld again.",
                    )
                    .clicked()
                {
                    self.shared.lock().rig_test = RigTest::Running;
                    let _ = self.rig_cmds.send(RigCommand::Test(self.rig_draft.clone()));
                }
                if self.rig_draft != self.config.rigctld {
                    ui.label(RichText::new("unsaved changes").color(warn_color(ui)));
                }
            });
            self.rig_test_result(ui, &rig_test);
            ui.label(
                RichText::new(format!(
                    "Point WSJT-X, VarAC etc. at rig \"Hamlib NET rigctl\", server {}:{}.",
                    self.config.rigctld.host, self.config.rigctld.port
                ))
                .weak(),
            );
        });
        if reload_models {
            self.load_models(ui.ctx().clone());
        }
    }

    fn rig_test_result(&mut self, ui: &mut egui::Ui, test: &RigTest) {
        match test {
            RigTest::Idle => {}
            RigTest::Running => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Testing the radio connection (up to 40 s)...");
                });
            }
            RigTest::Answered { hz, needs_no_handshake: false } => {
                ui.label(
                    RichText::new(format!("✔ The radio answered: {} MHz.", band::format_hz(*hz)))
                        .color(Color32::from_rgb(40, 170, 80)),
                );
            }
            RigTest::Answered { hz, needs_no_handshake: true } => {
                ui.label(
                    RichText::new(format!(
                        "✔ The radio answered ({} MHz), but only with handshake, RTS and DTR off.",
                        band::format_hz(*hz)
                    ))
                    .color(Color32::from_rgb(40, 170, 80)),
                );
                if ui.button("Use \"USB-serial cable (no handshake)\" and apply").clicked() {
                    self.rig_draft.no_handshake = true;
                    self.config.rigctld = self.rig_draft.clone();
                    self.save();
                    let _ = self.rig_cmds.send(RigCommand::Restart(self.config.rigctld.clone()));
                    self.shared.lock().rig_test = RigTest::Idle;
                }
            }
            RigTest::Failed(e) => {
                ui.label(RichText::new(format!("✘ The radio didn't answer: {e}")).color(warn_color(ui)));
                ui.label(
                    RichText::new(
                        "Check the rig model, the port, and that the baud matches the radio's menu. \
                         Close other programs that use the port. The log has details.",
                    )
                    .weak(),
                );
            }
        }
    }

    fn amp_section(&mut self, ui: &mut egui::Ui) {
        let (link, handshake, sent, devices) = {
            let s = self.shared.lock();
            (s.amp.clone(), s.amp_handshake, s.last_sent_hz, s.devices.clone())
        };
        ui.horizontal(|ui| {
            ui.strong("Amplifier (Bluetooth)");
            let (ok, text) = link_text(&link);
            indicator(ui, ok, &text, &text);
            if handshake {
                ui.label(RichText::new("handshake OK").weak());
            }
        });
        if let Some(hz) = sent {
            ui.label(format!("Last frequency sent to amp: {} MHz", band::format_hz(hz)));
        }

        ui.horizontal(|ui| {
            let busy = matches!(link, AmpLink::Scanning | AmpLink::NoAdapter(_));
            if ui.add_enabled(!busy, egui::Button::new("Scan")).clicked() {
                let _ = self.amp_cmds.send(AmpCommand::Scan);
            }
            let active = matches!(link, AmpLink::Connected(_) | AmpLink::Connecting(_) | AmpLink::Retrying(_));
            if ui.add_enabled(active, egui::Button::new("Disconnect")).clicked() {
                let _ = self.amp_cmds.send(AmpCommand::Disconnect);
            }
            let mut changed = ui.checkbox(&mut self.config.amp.auto_connect, "Reconnect at start-up").changed();
            changed |= ui
                .checkbox(&mut self.config.amp.report_ptt, "Report PTT to amp")
                .on_hover_text(
                    "Sends the radio's TX state (polled from rigctld) to the amp.\n\
                     Polling lags the real PTT, which risks hot-switching the amp's relays.\n\
                     Prefer keying the amp with a PTT cable or its RF sense.",
                )
                .changed();
            if changed {
                self.report_ptt.send_replace(self.config.amp.report_ptt);
                let _ = self.amp_cmds.send(AmpCommand::UpdateConfig(self.config.amp.clone()));
                self.save();
            }
        });

        if !devices.is_empty() {
            egui::Grid::new("devices").striped(true).num_columns(4).show(ui, |ui| {
                for d in &devices {
                    let name = d.name.as_deref().unwrap_or("(no name)");
                    if d.likely_amp {
                        ui.strong(name);
                    } else {
                        ui.label(name);
                    }
                    ui.monospace(&d.address);
                    ui.label(d.rssi.map(|r| format!("{r} dBm")).unwrap_or_default());
                    if ui.button("Connect").clicked() {
                        self.config.amp.address = Some(d.address.clone());
                        self.save();
                        let _ = self.amp_cmds.send(AmpCommand::Connect(d.address.clone()));
                    }
                    ui.end_row();
                }
            });
        } else if let Some(addr) = self.config.amp.address.clone() {
            ui.horizontal(|ui| {
                ui.label(format!("Saved amp: {addr}"));
                if !matches!(link, AmpLink::Connected(_) | AmpLink::Connecting(_)) && ui.button("Connect").clicked() {
                    let _ = self.amp_cmds.send(AmpCommand::Connect(addr.clone()));
                }
            });
        } else {
            ui.label(RichText::new("Press Scan to find the amp (its BT must not be connected to the radio).").weak());
        }
    }

    fn tuner_section(&mut self, ui: &mut egui::Ui) {
        let (link, status, sent, devices) = {
            let s = self.shared.lock();
            (s.tuner.clone(), s.tuner_status.clone(), s.tuner_sent_hz, s.tuner_devices.clone())
        };
        ui.horizontal(|ui| {
            ui.strong("Tuner (ATU-100, Bluetooth)");
            let (ok, text) = link_text(&link);
            indicator(ui, ok, &text, &text);
        });
        if let Some(hz) = sent {
            ui.label(format!("Last frequency sent to tuner: {} MHz", band::format_hz(hz)));
        }
        let connected = matches!(link, TunerLink::Connected(_));
        if connected {
            self.tuner_status(ui, status.as_ref());
        }

        ui.horizontal(|ui| {
            let can_scan = matches!(link, TunerLink::Idle);
            if ui.add_enabled(can_scan, egui::Button::new("Scan")).clicked() {
                let _ = self.tuner_cmds.send(TunerCommand::Scan);
            }
            let active = connected || matches!(link, TunerLink::Connecting(_) | TunerLink::Retrying(_));
            if ui
                .add_enabled(active, egui::Button::new("Disconnect"))
                .on_hover_text("Frees the tuner, for example for the ATU-100 Panel over Bluetooth.")
                .clicked()
            {
                let _ = self.tuner_cmds.send(TunerCommand::Disconnect);
            }
            if ui.checkbox(&mut self.config.tuner.auto_connect, "Reconnect at start-up").changed() {
                self.save();
            }
        });
        if !matches!(link, TunerLink::Idle) {
            return;
        }

        if !devices.is_empty() {
            egui::Grid::new("tuners").striped(true).num_columns(4).show(ui, |ui| {
                for d in &devices {
                    ui.strong(d.name.as_deref().unwrap_or("(no name)"));
                    ui.monospace(&d.address);
                    ui.label(d.rssi.map(|r| format!("{r} dBm")).unwrap_or_default());
                    if ui.button("Connect").clicked() {
                        self.config.tuner.address = Some(d.address.clone());
                        self.save();
                        let _ = self.tuner_cmds.send(TunerCommand::Connect(d.address.clone()));
                    }
                    ui.end_row();
                }
            });
        } else if let Some(addr) = self.config.tuner.address.clone() {
            ui.horizontal(|ui| {
                ui.label(format!("Saved tuner: {addr}"));
                if ui.button("Connect").clicked() {
                    let _ = self.tuner_cmds.send(TunerCommand::Connect(addr.clone()));
                }
            });
        } else {
            ui.label(RichText::new("Press Scan to find an ATU-100 with the ESP32 Bluetooth module.").weak());
        }
    }

    /// Readings and controls while the tuner is connected.
    fn tuner_status(&self, ui: &mut egui::Ui, status: Option<&TunerStatus>) {
        let Some(st) = status else {
            ui.label(RichText::new("Waiting for the tuner's status...").weak());
            return;
        };
        if !st.online {
            ui.label(RichText::new("The module is connected, but the tuner itself is not answering it.").color(warn_color(ui)));
        }
        let show = |v: Option<String>| v.filter(|_| st.online).unwrap_or_else(|| "--".into());
        ui.horizontal(|ui| {
            let big = |text: String| RichText::new(text).size(20.0).strong();
            ui.label("SWR");
            ui.label(big(show(st.swr.map(|v| format!("{v:.2}")))));
            ui.add_space(12.0);
            ui.label("Power");
            ui.label(big(show(st.power_w.map(|v| format!("{v:.1} W")))));
            ui.add_space(12.0);
            ui.label(format!(
                "L {}   C {}",
                show(st.l_uh.map(|v| format!("{v:.2} µH"))),
                show(st.c_pf.map(|v| format!("{v:.0} pF")))
            ));
            if st.tuning {
                ui.strong("TUNING");
            }
            if st.overload {
                ui.label(RichText::new("OVERLOAD").strong().color(Color32::RED));
            }
        });
        ui.horizontal(|ui| {
            let send = |line| {
                let _ = self.tuner_cmds.send(TunerCommand::Send(line));
            };
            if ui
                .add_enabled(st.online && !st.tuning, egui::Button::new("Tune"))
                .on_hover_text("Starts a tune. Key the radio for it, at low power and with the amp not amplifying.")
                .clicked()
            {
                send("TUNE");
            }
            if ui.add_enabled(st.online, egui::Button::selectable(st.bypass, "Bypass")).clicked() {
                send(if st.bypass { "BYPASS OFF" } else { "BYPASS ON" });
            }
            if ui
                .add_enabled(st.online, egui::Button::selectable(st.auto, "Auto"))
                .on_hover_text("The tuner starts a tune by itself when the SWR is high.")
                .clicked()
            {
                send(if st.auto { "AUTO OFF" } else { "AUTO ON" });
            }
            if let Some(band) = &st.band {
                let saved = if st.saved_bands.contains(band) { "has saved settings" } else { "nothing saved yet" };
                ui.label(RichText::new(format!("{band}: {saved}")).weak());
            }
        });
    }

    fn log_panel(&self, ui: &mut egui::Ui) {
        ui.strong("Log");
        egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
            for line in &self.shared.lock().log {
                ui.monospace(line);
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        crate::frame_shown();
        let ctx = ui.ctx().clone();
        self.poll_models();
        egui::Panel::top("top").show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("log").resizable(true).default_size(140.0).show(ui, |ui| self.log_panel(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                self.frequency_panel(ui);
                ui.separator();
                self.rig_section(ui);
                ui.separator();
                self.amp_section(ui);
                ui.separator();
                self.tuner_section(ui);
            });
        });
        // Background tasks update shared state; refresh a few times a second.
        ctx.request_repaint_after(Duration::from_millis(200));
    }
}

fn apply_theme(ctx: &egui::Context, theme: ThemeChoice) {
    ctx.set_theme(match theme {
        ThemeChoice::System => egui::ThemePreference::System,
        ThemeChoice::Light => egui::ThemePreference::Light,
        ThemeChoice::Dark => egui::ThemePreference::Dark,
    });
}

/// USB-serial chips whose cables usually carry only TX, RX and ground.
fn is_basic_usb_serial(description: &str) -> bool {
    let d = description.to_ascii_uppercase();
    ["CH340", "CH341", "CH343", "CH9102", "PL2303", "CP210"].iter().any(|chip| d.contains(chip))
}

/// Whether a Bluetooth link is up, and its state in words.
fn link_text(link: &AmpLink) -> (bool, String) {
    match link {
        AmpLink::Idle => (false, "idle".to_owned()),
        AmpLink::NoAdapter(e) => (false, e.clone()),
        AmpLink::Scanning => (false, "scanning...".to_owned()),
        AmpLink::Connecting(a) => (false, format!("connecting to {a}...")),
        AmpLink::Retrying(a) => (false, format!("lost {a}, retrying...")),
        AmpLink::Connected(a) => (true, format!("connected to {a}")),
    }
}

fn warn_color(ui: &egui::Ui) -> Color32 {
    ui.visuals().warn_fg_color
}

fn indicator(ui: &mut egui::Ui, ok: bool, ok_text: &str, bad_text: &str) {
    let (color, text) = if ok {
        (Color32::from_rgb(40, 170, 80), ok_text)
    } else {
        (Color32::from_rgb(200, 70, 60), bad_text)
    };
    ui.label(RichText::new("●").color(color));
    ui.label(text);
}
