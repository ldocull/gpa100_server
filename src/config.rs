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
    /// Path to the rigctld executable, or just `rigctld`: see [`rigctld_program`].
    pub path: String,
    /// Hamlib rig model number (`rigctl -l` lists them).
    pub model: u32,
    /// Radio's serial port, e.g. `COM5` or `/dev/ttyUSB0`.
    pub serial_port: String,
    pub baud: u32,
    /// Address rigctld listens on, and that we (and WSJT-X, VarAC...) connect to.
    pub host: String,
    pub port: u16,
    /// The radio's USB-serial cable has no RTS/CTS handshake lines (CH340,
    /// many FTDI and CP210x leads): tell Hamlib not to use them. See
    /// [`NO_HANDSHAKE_CONF`].
    pub no_handshake: bool,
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
            no_handshake: false,
            extra_args: String::new(),
            poll_ms: 250,
        }
    }
}

/// Hamlib settings for a cable without handshake lines. Some rig profiles (the
/// Kenwood TS-590S, used for the FX4CR and similar radios, among them) ask for
/// RTS/CTS flow control; through a cable that lacks those lines every command
/// then times out. Holding RTS and DTR low also keeps them from keying or
/// resetting radios that read them.
pub const NO_HANDSHAKE_CONF: &str = "--set-conf=serial_handshake=None,rts_state=OFF,dtr_state=OFF";

impl RigctldConfig {
    /// Arguments that open the radio, shared by rigctld and rigctl: model,
    /// serial port and baud, the no-handshake settings, then the extra arguments.
    pub fn radio_args(&self) -> Vec<String> {
        let mut args = vec!["-m".to_owned(), self.model.to_string()];
        let port = self.serial_port.trim();
        if !port.is_empty() {
            args.extend(["-r".to_owned(), port.to_owned(), "-s".to_owned(), self.baud.to_string()]);
            if self.no_handshake {
                args.push(NO_HANDSHAKE_CONF.to_owned());
            }
        }
        args.extend(self.extra_args.split_whitespace().map(str::to_owned));
        args
    }
}

/// Where the Windows installer puts its own copy of Hamlib, relative to our .exe.
const BUNDLED_RIGCTLD: &str = "hamlib/bin/rigctld.exe";

/// The program to run for the configured rigctld `path`.
///
/// A bare `rigctld` (the default) means the copy of Hamlib that the Windows
/// installer put next to this program, when there is one, and otherwise the
/// `rigctld` found on PATH. Any other value is used as it is.
pub fn rigctld_program(path: &str) -> PathBuf {
    let path = path.trim();
    if is_bare_rigctld(path) {
        let bundled = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join(BUNDLED_RIGCTLD)));
        if let Some(bundled) = bundled.filter(|p| p.is_file()) {
            return bundled;
        }
    }
    PathBuf::from(if path.is_empty() { "rigctld" } else { path })
}

/// The `rigctl` that goes with the configured rigctld: the one in the same
/// folder when there is one, otherwise `rigctl` from PATH.
pub fn rigctl_program(rigctld_path: &str) -> PathBuf {
    let rigctld = rigctld_program(rigctld_path);
    let name = if cfg!(windows) { "rigctl.exe" } else { "rigctl" };
    match rigctld.parent().filter(|d| !d.as_os_str().is_empty()) {
        Some(dir) if dir.join(name).is_file() => dir.join(name),
        _ => PathBuf::from(name),
    }
}

fn is_bare_rigctld(path: &str) -> bool {
    path.is_empty() || path.eq_ignore_ascii_case("rigctld") || path.eq_ignore_ascii_case("rigctld.exe")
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TunerConfig {
    /// Bluetooth address of the ATU-100 to reconnect to.
    pub address: Option<String>,
    pub auto_connect: bool,
}

impl Default for TunerConfig {
    fn default() -> Self {
        Self { address: None, auto_connect: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub theme: ThemeChoice,
    pub rigctld: RigctldConfig,
    pub amp: AmpConfig,
    pub tuner: TunerConfig,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_rigctld_path_is_kept() {
        let p = r"C:\Hamlib\bin\rigctld.exe";
        assert_eq!(rigctld_program(p), PathBuf::from(p));
        assert_eq!(rigctld_program(" /usr/local/bin/rigctld "), PathBuf::from("/usr/local/bin/rigctld"));
    }

    #[test]
    fn bare_rigctld_falls_back_to_path() {
        // No hamlib/ folder next to the test binary, so PATH is used.
        assert_eq!(rigctld_program("rigctld"), PathBuf::from("rigctld"));
        assert_eq!(rigctld_program(""), PathBuf::from("rigctld"));
        assert!(is_bare_rigctld("RIGCTLD.EXE"));
        assert!(!is_bare_rigctld("rigctld-4.6"));
    }

    #[test]
    fn no_handshake_adds_set_conf() {
        let mut cfg = RigctldConfig {
            model: 2031,
            serial_port: "COM8".into(),
            baud: 115_200,
            extra_args: " -vv ".into(),
            ..RigctldConfig::default()
        };
        assert_eq!(cfg.radio_args(), ["-m", "2031", "-r", "COM8", "-s", "115200", "-vv"]);
        cfg.no_handshake = true;
        assert_eq!(cfg.radio_args(), ["-m", "2031", "-r", "COM8", "-s", "115200", NO_HANDSHAKE_CONF, "-vv"]);
        // Without a serial port (network rigs) there is nothing to hand-shake.
        cfg.serial_port.clear();
        assert_eq!(cfg.radio_args(), ["-m", "2031", "-vv"]);
    }

    #[test]
    fn old_config_files_still_load() {
        let cfg: Config = toml::from_str("[rigctld]\nmodel = 2031\n").unwrap();
        assert!(!cfg.rigctld.no_handshake);
        assert_eq!(cfg.rigctld.model, 2031);
        assert_eq!(cfg.tuner, TunerConfig::default());
    }
}
