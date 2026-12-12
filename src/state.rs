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
    pub amp: AmpLink,
    pub amp_handshake: bool,
    pub last_sent_hz: Option<u64>,
    pub devices: Vec<FoundDevice>,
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
        tracing::info!("{msg}");
        let line = format!("{}  {msg}", clock());
        let mut s = self.lock();
        s.log.push_back(line);
        while s.log.len() > 500 {
            s.log.pop_front();
        }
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
