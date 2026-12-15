//! Lists what can be picked in the settings: Hamlib rig models (from
//! `rigctld -l`) and the serial ports present on this machine.

use std::process::Command;

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RigModel {
    pub id: u32,
    pub mfg: String,
    pub model: String,
}

impl RigModel {
    pub fn label(&self) -> String {
        format!("{} {}  ({})", self.mfg, self.model, self.id)
    }
}

/// Runs `<rigctld> -l` and parses the model table.
pub fn list_rig_models(rigctld_path: &str) -> Result<Vec<RigModel>> {
    let program = crate::config::rigctld_program(rigctld_path);
    let rigctld_path = program.display();
    let mut cmd = Command::new(&program);
    cmd.arg("-l");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd
        .output()
        .with_context(|| format!("could not run '{rigctld_path} -l' (is Hamlib installed?)"))?;
    let models = parse_rig_list(&String::from_utf8_lossy(&out.stdout));
    if models.is_empty() {
        bail!("'{rigctld_path} -l' returned no rig models");
    }
    Ok(models)
}

/// Parses the fixed-width table printed by `rigctl -l` / `rigctld -l`, using
/// the header's column positions (names such as "NET rigctl" contain spaces).
pub fn parse_rig_list(text: &str) -> Vec<RigModel> {
    let mut lines = text.lines();
    let Some(header) = lines.find(|l| l.contains("Mfg") && l.contains("Model")) else {
        return Vec::new();
    };
    let (Some(mfg_at), Some(model_at), Some(ver_at)) =
        (header.find("Mfg"), header.find("Model"), header.find("Version"))
    else {
        return Vec::new();
    };
    let mut models: Vec<RigModel> = lines
        .filter_map(|line| {
            let id = line.get(..mfg_at)?.trim().parse().ok()?;
            let mfg = line.get(mfg_at..model_at)?.trim().to_owned();
            let model = line.get(model_at..ver_at)?.trim().to_owned();
            Some(RigModel { id, mfg, model })
        })
        .collect();
    models.sort_by(|a, b| (&a.mfg, &a.model).cmp(&(&b.mfg, &b.model)));
    models
}

#[derive(Debug, Clone)]
pub struct PortInfo {
    pub name: String,
    pub description: String,
}

pub fn list_serial_ports() -> Vec<PortInfo> {
    let mut ports: Vec<PortInfo> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            let description = match p.port_type {
                serialport::SerialPortType::UsbPort(u) => {
                    // Windows product strings often repeat the maker and end in "(COMn)".
                    let product = u.product.map(|s| {
                        s.trim_end_matches(&format!("({})", p.port_name)).trim().to_owned()
                    });
                    let text = match (u.manufacturer, product) {
                        (Some(m), Some(p)) if p.starts_with(&m) => p,
                        (m, p) => [m, p].into_iter().flatten().collect::<Vec<_>>().join(" "),
                    };
                    if text.is_empty() { format!("USB {:04X}:{:04X}", u.vid, u.pid) } else { text }
                }
                serialport::SerialPortType::BluetoothPort => "Bluetooth".into(),
                serialport::SerialPortType::PciPort => "PCI".into(),
                serialport::SerialPortType::Unknown => String::new(),
            };
            PortInfo { name: p.port_name, description }
        })
        .collect();
    // COM3 before COM10.
    ports.sort_by_key(|p| {
        let digits: String = p.name.chars().filter(char::is_ascii_digit).collect();
        (p.name.trim_end_matches(|c: char| c.is_ascii_digit()).to_owned(), digits.parse::<u32>().unwrap_or(0))
    });
    ports
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs Hamlib installed: `cargo test -- --ignored --nocapture`
    /// (set RIGCTLD to its full path if it is not on PATH).
    #[test]
    #[ignore]
    fn real_rigctld_and_ports() {
        let path = std::env::var("RIGCTLD").unwrap_or_else(|_| "rigctld".into());
        let models = list_rig_models(&path).unwrap();
        println!("{} rig models", models.len());
        assert!(models.iter().any(|m| m.id == 2045 && m.model == "KX3"));
        for p in list_serial_ports() {
            println!("port {}  {}", p.name, p.description);
        }
    }

    #[test]
    fn parses_rig_table() {
        let text = " Rig #  Mfg                    Model                   Version         Status      Macro\n\
                    \x20    2  Hamlib                 NET rigctl              20250211.0      Stable      RIG_MODEL_NETRIGCTL\n\
                    \x20 2045  Elecraft               KX3                     20250515.22     Stable      RIG_MODEL_KX3\n\
                    \x2016002  Ten-Tec                TT-538 Jupiter          20240913.0      Stable      RIG_MODEL_TT538\n";
        let m = parse_rig_list(text);
        assert_eq!(m.len(), 3);
        assert_eq!(m[0], RigModel { id: 2045, mfg: "Elecraft".into(), model: "KX3".into() });
        assert_eq!(m[1].model, "NET rigctl");
        assert_eq!(m[2], RigModel { id: 16002, mfg: "Ten-Tec".into(), model: "TT-538 Jupiter".into() });
    }
}
