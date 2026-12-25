//! State shared between the background tasks and the GUI.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

/// What the radio is doing, as last read from rigctld.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RigState {
    pub connected: bool,
    pub freq_hz: Option<u64>,
    pub ptt: bool,
}

/// Result of the "Test connection" button.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum RigTest {
    #[default]
    Idle,
    Running,
    /// The radio reported this frequency. `needs_no_handshake`: only after
    /// handshake, RTS and DTR were turned off.
    Answered { hz: u64, needs_no_handshake: bool },
    Failed(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum AmpLink {
    #[default]
    Idle,
    NoAdapter(String),
    Scanning,
    Connecting(String),
    Connected(String),
    Retrying(String),
}

/// The tuner's link goes through the same states as the amp's.
pub type TunerLink = AmpLink;

/// The tuner's last STATUS line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TunerStatus {
    /// The tuner itself is answering its ESP32 module.
    pub online: bool,
    pub swr: Option<f32>,
    pub power_w: Option<f32>,
    pub l_uh: Option<f32>,
    pub c_pf: Option<f32>,
    pub auto: bool,
    pub bypass: bool,
    pub tuning: bool,
    pub overload: bool,
    pub band: Option<String>,
    /// Bands with a saved L/C setting.
    pub saved_bands: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct FoundDevice {
    pub address: String,
    pub name: Option<String>,
    pub rssi: Option<i16>,
    /// Advertises the FFE0 serial service (or is named like a GPA100).
    pub likely_amp: bool,
}

#[derive(Default)]
pub struct Status {
    pub rigctld_running: bool,
    pub rig: RigState,
    pub rig_test: RigTest,
    pub amp: AmpLink,
    pub amp_handshake: bool,
    pub last_sent_hz: Option<u64>,
    pub devices: Vec<FoundDevice>,
    pub tuner: TunerLink,
    pub tuner_status: Option<TunerStatus>,
    pub tuner_sent_hz: Option<u64>,
    pub tuner_devices: Vec<FoundDevice>,
    pub log: VecDeque<String>,
}

#[derive(Clone, Default)]
pub struct Shared(Arc<Mutex<Status>>);

impl Shared {
    pub fn lock(&self) -> MutexGuard<'_, Status> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn log(&self, msg: impl Into<String>) {
        let msg = msg.into();
        // Reaches the log pane through `PaneWriter`, like every other tracing event.
        tracing::info!("{msg}");
    }

    fn push_line(&self, text: &str) {
        let mut s = self.lock();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            s.log.push_back(format!("{}  {}", clock(), line.trim_end()));
        }
        while s.log.len() > 500 {
            s.log.pop_front();
        }
    }
}

/// A `tracing` writer that appends formatted events to the GUI's log pane,
/// so nothing needs a console window.
pub struct PaneWriter(Shared);

impl std::io::Write for PaneWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // The fmt layer writes each event in a single call.
        self.0.push_line(&String::from_utf8_lossy(buf));
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Shared {
    type Writer = PaneWriter;

    fn make_writer(&'a self) -> Self::Writer {
        PaneWriter(self.clone())
    }
}

/// UTC wall-clock time as HH:MM:SS (no timezone crate needed).
fn clock() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{:02}:{:02}:{:02}Z", (secs / 3600) % 24, (secs / 60) % 60, secs % 60)
}
