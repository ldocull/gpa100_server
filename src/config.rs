use std::path::PathBuf;

use anyhow::Context;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RigctldConfig {
    /// Start and supervise rigctld ourselves. If false, connect to one that is already running.
    pub manage: bool,
    /// Path to the rigctld executable (or just `rigctld` if it is on PATH).
    pub path: String,
    /// Hamlib rig model number (`rigctl -l` lists them).
    pub model: u32,
    /// Radio's serial port, e.g. `COM5` or `/dev/ttyUSB0`.
    pub serial_port: String,
    pub baud: u32,
    /// Address rigctld listens on, and that we (and WSJT-X, VarAC...) connect to.
    pub host: String,
    pub port: u16,
    /// Extra arguments for rigctld, split on whitespace.
    pub extra_args: String,
    pub poll_ms: u64,
}

impl Default for RigctldConfig {
    fn default() -> Self {
        Self {
            manage: true,
            path: "rigctld".into(),
            model: 2045, // Elecraft KX3
            serial_port: if cfg!(windows) { "COM3".into() } else { "/dev/ttyUSB0".into() },
            baud: 38_400,
            host: "127.0.0.1".into(),
            port: 4532,
            extra_args: String::new(),
            poll_ms: 250,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AmpConfig {
    /// Bluetooth address of the amp to reconnect to.
    pub address: Option<String>,
    pub auto_connect: bool,
    /// Report the radio's PTT state to the amp. Off by default: rigctld polling
    /// lags the real PTT line, so the amp should be keyed by wire or RF sense.
    pub report_ptt: bool,
}

impl Default for AmpConfig {
    fn default() -> Self {
        Self { address: None, auto_connect: true, report_ptt: false }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub theme: ThemeChoice,
    pub rigctld: RigctldConfig,
    pub amp: AmpConfig,
}

impl Config {
    /// `GPA100_SERVER_CONFIG` overrides the location (e.g. for a portable install).
    pub fn path() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("GPA100_SERVER_CONFIG").filter(|p| !p.is_empty()) {
            return Some(PathBuf::from(p));
        }
        directories::ProjectDirs::from("", "", "gpa100_server")
            .map(|d| d.config_dir().join("config.toml"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::path() else { return Self::default() };
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
                tracing::warn!("ignoring unreadable config {}: {e}", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path().context("no config directory on this system")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, toml::to_string_pretty(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }
}
