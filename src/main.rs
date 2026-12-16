// A GUI app on Windows: never open a console window (all output goes to the log pane).
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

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

/// Where the log file goes: next to the settings, so it survives without a console.
/// Windows: `%APPDATA%\\gpa100_server\\config\\gpa100_server.log`.
fn log_file_path() -> Option<std::path::PathBuf> {
    Config::path().map(|p| p.with_file_name("gpa100_server.log"))
}

/// Opens a fresh log file, keeping the previous run's as `gpa100_server.old.log`.
fn open_log_file() -> Option<std::fs::File> {
    let path = log_file_path()?;
    std::fs::create_dir_all(path.parent()?).ok()?;
    let _ = std::fs::rename(&path, path.with_file_name("gpa100_server.old.log"));
    std::fs::File::create(&path).ok()
}

/// Log to the GUI's log pane, to a log file, and to the terminal when there is
/// one (Linux). `RUST_LOG=gpa100_server=debug` adds every Bluetooth frame.
fn init_logging(shared: &Shared) {
    use tracing_subscriber::prelude::*;

    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "gpa100_server=info".into());
    let pane = tracing_subscriber::fmt::layer()
        .with_writer(shared.clone())
        .with_ansi(false)
        .with_target(false)
        .with_level(false)
        .without_time();
    let file = open_log_file().map(|f| {
        tracing_subscriber::fmt::layer()
            .with_writer(std::sync::Mutex::new(f))
            .with_ansi(false)
            .with_target(false)
    });
    let terminal = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
    tracing_subscriber::registry()
        .with(filter)
        .with(pane)
        .with(file)
        .with(terminal)
        .init();

    // Without a console a panic message would vanish: put it in the log too.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("internal error: {info}");
        default_hook(info);
    }));
}

/// Tells the user why the app could not start. Without this a GUI app on
/// Windows that fails before its window opens just vanishes.
fn startup_failed(msg: &str) {
    tracing::error!("{msg}");
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let text = wide(msg);
        let caption = wide("GPA100 Server could not start");
        // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                caption.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

/// The renderers to try, in order. `GPA100_RENDERER=glow` (OpenGL) or
/// `GPA100_RENDERER=wgpu` (DirectX 12 / Vulkan) forces one.
fn renderers() -> Vec<eframe::Renderer> {
    use eframe::Renderer::{Glow, Wgpu};
    match std::env::var("GPA100_RENDERER")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "glow" | "opengl" | "gl" => vec![Glow],
        "wgpu" => vec![Wgpu],
        _ => vec![Wgpu, Glow],
    }
}

/// What the GUI is built from. Kept aside so a second renderer can be tried
/// when the first can't open a window.
struct Parts {
    runtime: tokio::runtime::Runtime,
    shared: Shared,
    config: Config,
    rig_cmd_tx: mpsc::UnboundedSender<rigctld::RigCommand>,
    amp_cmd_tx: mpsc::UnboundedSender<amp::AmpCommand>,
    report_ptt_tx: watch::Sender<bool>,
}

fn main() {
    let shared = Shared::default();
    init_logging(&shared);
    tracing::info!(
        "GPA100 Server v{} on {} {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );

    let config = Config::load();
    if let Some(p) = Config::path() {
        shared.log(format!("settings: {}", p.display()));
    }

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(r) => r,
        Err(e) => {
            startup_failed(&format!("Could not start the background tasks: {e}"));
            std::process::exit(1);
        }
    };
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

    let parts = std::cell::RefCell::new(Some(Parts {
        runtime,
        shared,
        config,
        rig_cmd_tx,
        amp_cmd_tx,
        report_ptt_tx,
    }));

    let title = format!("WR9R GPA100 Server v{}", env!("CARGO_PKG_VERSION"));
    let mut errors = Vec::new();
    for renderer in renderers() {
        let mut viewport = eframe::egui::ViewportBuilder::default()
            .with_title(&title)
            .with_inner_size([560.0, 640.0])
            .with_min_inner_size([420.0, 420.0]);
        if let Some(icon) = window_icon() {
            viewport = viewport.with_icon(icon);
        }
        let options = eframe::NativeOptions {
            viewport,
            renderer,
            ..Default::default()
        };
        tracing::info!("opening the window with the {renderer} renderer");
        // A renderer that panics instead of returning an error counts as failed too.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            eframe::run_native(
                "GPA100 Server",
                options,
                Box::new(|cc| {
                    let p = parts.borrow_mut().take().ok_or("the window was already created")?;
                    Ok(Box::new(gui::App::new(
                        cc,
                        p.runtime,
                        p.shared,
                        p.config,
                        p.rig_cmd_tx,
                        p.amp_cmd_tx,
                        p.report_ptt_tx,
                    )))
                }),
            )
        }))
        .unwrap_or_else(|_| Err(eframe::Error::AppCreation("the renderer crashed".into())));
        match result {
            Ok(()) => return,
            // The app ran and then failed: another renderer won't help.
            Err(e) if parts.borrow().is_none() => {
                startup_failed(&format!("GPA100 Server stopped: {e}"));
                std::process::exit(1);
            }
            Err(e) => {
                tracing::warn!("the {renderer} renderer failed: {e}");
                errors.push(format!("{renderer}: {e}"));
            }
        }
    }

    let log = log_file_path()
        .map(|p| format!("\n\nDetails are in {}", p.display()))
        .unwrap_or_default();
    startup_failed(&format!(
        "Could not open a window. The graphics driver may need updating.\n\n{}{log}",
        errors.join("\n")
    ));
    std::process::exit(1);
}
