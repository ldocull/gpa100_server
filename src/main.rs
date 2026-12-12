// Hide the console window in Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod amp;
mod band;
mod civ;
mod config;
mod discover;
mod gui;
mod rigctld;
mod state;

use tokio::sync::{mpsc, watch};

use crate::config::Config;
use crate::state::{RigState, Shared};

/// The window icon: the largest PNG image inside wr9r.ico.
fn window_icon() -> Option<eframe::egui::IconData> {
    const ICO: &[u8] = include_bytes!("../wr9r.ico");
    let count = usize::from(u16::from_le_bytes(ICO.get(4..6)?.try_into().ok()?));
    let png = (0..count)
        .filter_map(|i| {
            let entry = ICO.get(6 + 16 * i..6 + 16 * (i + 1))?;
            let width = if entry[0] == 0 { 256 } else { u32::from(entry[0]) };
            let size = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
            let offset = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
            let data = ICO.get(offset..offset + size)?;
            data.starts_with(b"\x89PNG").then_some((width, data))
        })
        .max_by_key(|(width, _)| *width)?
        .1;
    eframe::icon_data::from_png_bytes(png).ok()
}

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "gpa100_server=info".into()),
        )
        .init();

    let config = Config::load();
    let shared = Shared::default();
    if let Some(p) = Config::path() {
        shared.log(format!("settings: {}", p.display()));
    }

    let runtime = tokio::runtime::Runtime::new().expect("failed to start tokio runtime");
    let (rig_tx, rig_rx) = watch::channel(RigState::default());
    let (report_ptt_tx, report_ptt_rx) = watch::channel(config.amp.report_ptt);
    let (rig_cmd_tx, rig_cmd_rx) = mpsc::unbounded_channel();
    let (amp_cmd_tx, amp_cmd_rx) = mpsc::unbounded_channel();

    runtime.spawn(rigctld::run(
        config.rigctld.clone(),
        report_ptt_rx,
        shared.clone(),
        rig_tx,
        rig_cmd_rx,
    ));
    runtime.spawn(amp::run(config.amp.clone(), shared.clone(), rig_rx, amp_cmd_rx));

    let title = format!("GPA100 Server v{}", env!("CARGO_PKG_VERSION"));
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title(&title)
        .with_inner_size([560.0, 640.0])
        .with_min_inner_size([420.0, 420.0]);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(
        "GPA100 Server",
        options,
        Box::new(move |cc| {
            Ok(Box::new(gui::App::new(
                cc,
                runtime,
                shared,
                config,
                rig_cmd_tx,
                amp_cmd_tx,
                report_ptt_tx,
            )))
        }),
    )
}
