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
mod tuner;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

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
/// `GPA100_RENDERER=wgpu` (DirectX 12 / Vulkan) forces one. Without it, the
/// renderer remembered after a hang (see [`watch_startup`]) goes first.
fn renderers() -> Vec<eframe::Renderer> {
    use eframe::Renderer::{Glow, Wgpu};
    match std::env::var("GPA100_RENDERER").unwrap_or_default().to_ascii_lowercase().as_str() {
        "glow" | "opengl" | "gl" => vec![Glow],
        "wgpu" => vec![Wgpu],
        _ if remembered_glow() => vec![Glow, Wgpu],
        _ => vec![Wgpu, Glow],
    }
}

/// Marks this PC as one where wgpu hangs, so later starts go straight to OpenGL.
/// Delete it to try wgpu again.
fn renderer_marker() -> Option<std::path::PathBuf> {
    Config::path().map(|p| p.with_file_name("use-opengl"))
}

fn remembered_glow() -> bool {
    renderer_marker().is_some_and(|p| p.exists())
}

/// Set by the GUI when it has drawn its first frame.
static FIRST_FRAME: AtomicBool = AtomicBool::new(false);

/// Called by the GUI on every frame; logs the first one.
pub fn frame_shown() {
    if !FIRST_FRAME.swap(true, Ordering::SeqCst) {
        tracing::info!("window is up");
    }
}

/// How long the window may take to draw its first frame before wgpu counts as hung.
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(20);

/// Starts the radio, amp and tuner tasks once the window has drawn its first frame.
///
/// On some PCs (old or generic graphics drivers) wgpu neither works nor fails:
/// the window never appears. When `restart_with_glow` is set and no frame comes
/// within [`FIRST_FRAME_TIMEOUT`], this remembers to use OpenGL from now on and
/// restarts the app. Nothing has been started yet (rigctld included), so
/// leaving the hung process is safe.
fn watch_startup(start_tasks: impl FnOnce() + Send + 'static, restart_with_glow: bool) {
    std::thread::spawn(move || {
        let started = Instant::now();
        while !FIRST_FRAME.load(Ordering::SeqCst) {
            if restart_with_glow && started.elapsed() > FIRST_FRAME_TIMEOUT {
                tracing::warn!(
                    "no window after {} s with wgpu: restarting with OpenGL, and using it from now on",
                    FIRST_FRAME_TIMEOUT.as_secs()
                );
                if let Some(marker) = renderer_marker() {
                    let _ = std::fs::write(&marker, "wgpu hung at startup on this PC; delete this file to try it again\n");
                }
                match std::env::current_exe() {
                    Ok(exe) => match std::process::Command::new(exe).env("GPA100_RENDERER", "glow").spawn() {
                        Ok(_) => std::process::exit(0),
                        Err(e) => startup_failed(&format!("Could not restart with OpenGL: {e}")),
                    },
                    Err(e) => startup_failed(&format!("Could not restart with OpenGL: {e}")),
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        start_tasks();
    });
}

/// What the GUI is built from. Kept aside so a second renderer can be tried
/// when the first can't open a window.
struct Parts {
    runtime: tokio::runtime::Runtime,
    shared: Shared,
    config: Config,
    rig_cmd_tx: mpsc::UnboundedSender<rigctld::RigCommand>,
    amp_cmd_tx: mpsc::UnboundedSender<amp::AmpCommand>,
    tuner_cmd_tx: mpsc::UnboundedSender<tuner::TunerCommand>,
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
    let (tuner_cmd_tx, tuner_cmd_rx) = mpsc::unbounded_channel();

    let order = renderers();
    let handle = runtime.handle().clone();
    let (task_shared, task_config) = (shared.clone(), config.clone());
    watch_startup(
        move || {
            handle.spawn(rigctld::run(
                task_config.rigctld.clone(),
                report_ptt_rx,
                task_shared.clone(),
                rig_tx,
                rig_cmd_rx,
            ));
            handle.spawn(tuner::run(task_config.tuner, task_shared.clone(), rig_rx.clone(), tuner_cmd_rx));
            handle.spawn(amp::run(task_config.amp, task_shared, rig_rx, amp_cmd_rx));
        },
        order.first() == Some(&eframe::Renderer::Wgpu) && order.len() > 1,
    );

    let parts = std::cell::RefCell::new(Some(Parts {
        runtime,
        shared,
        config,
        rig_cmd_tx,
        amp_cmd_tx,
        tuner_cmd_tx,
        report_ptt_tx,
    }));

    let title = format!("WR9R GPA100 Server v{}", env!("CARGO_PKG_VERSION"));
    let mut errors = Vec::new();
    for renderer in order {
        let mut viewport = eframe::egui::ViewportBuilder::default()
            .with_title(&title)
            .with_inner_size([560.0, 760.0])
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
                        p.tuner_cmd_tx,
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
