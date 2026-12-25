//! Bluetooth LE link to the GPA100.
//!
//! The amp is a BLE peripheral exposing a serial bridge: service 0xFFE0 with
//! characteristic 0xFFE1 (notify + write). We act as the central, impersonate
//! an IC-705 on CI-V, answer its polls, and push the frequency on every change.
//! The amp stops advertising while any client is connected, so close the
//! radio's or any phone app's connection first.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use btleplug::api::bleuuid::uuid_from_u16;
use btleplug::api::{
    Central, CentralEvent, CharPropFlags, Characteristic, Manager as _, Peripheral as _,
    ScanFilter, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, interval, sleep, timeout};
use uuid::Uuid;

use crate::civ::{self, AmpRequest, FrameParser};
use crate::config::AmpConfig;
use crate::state::{AmpLink, FoundDevice, RigState, Shared};
use crate::tuner::is_tuner_name;

pub const SERVICE_UUID: Uuid = uuid_from_u16(0xFFE0);
pub const CHAR_UUID: Uuid = uuid_from_u16(0xFFE1);

const SCAN_TIME: Duration = Duration::from_secs(6);
const FIND_TIMEOUT: Duration = Duration::from_secs(12);
const RETRY_DELAY: Duration = Duration::from_secs(5);

pub enum AmpCommand {
    Scan,
    Connect(String),
    Disconnect,
    UpdateConfig(AmpConfig),
}

enum SessionEnd {
    Lost,
    UserDisconnect,
    Switch(String),
    Shutdown,
}

pub async fn first_adapter() -> Result<Adapter> {
    let manager = Manager::new().await.context("Bluetooth is unavailable")?;
    manager
        .adapters()
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no Bluetooth adapter found"))
}

async fn describe(p: &Peripheral) -> Option<FoundDevice> {
    let props = p.properties().await.ok().flatten()?;
    let name = props.local_name.clone();
    // The ATU-100 offers the same service, but it has its own link (tuner.rs).
    if is_tuner_name(name.as_deref()) {
        return None;
    }
    let named_like_amp = name
        .as_deref()
        .is_some_and(|n| n.to_ascii_uppercase().contains("GPA") || n.starts_with("XG"));
    Some(FoundDevice {
        address: props.address.to_string(),
        likely_amp: props.services.contains(&SERVICE_UUID) || named_like_amp,
        name,
        rssi: props.rssi,
    })
}

async fn scan(central: &Adapter, shared: &Shared) -> Result<()> {
    shared.lock().amp = AmpLink::Scanning;
    central.start_scan(ScanFilter::default()).await?;
    sleep(SCAN_TIME).await;
    let _ = central.stop_scan().await;
    let mut found = Vec::new();
    for p in central.peripherals().await? {
        if let Some(d) = describe(&p).await
            && (d.likely_amp || d.name.is_some()) {
                found.push(d);
            }
    }
    found.sort_by_key(|d| (!d.likely_amp, -i32::from(d.rssi.unwrap_or(-127))));
    let likely = found.iter().filter(|d| d.likely_amp).count();
    shared.log(format!("scan found {} named devices, {likely} likely GPA100", found.len()));
    let mut s = shared.lock();
    s.devices = found;
    s.amp = AmpLink::Idle;
    Ok(())
}

async fn find_and_connect(central: &Adapter, address: &str) -> Result<(Peripheral, Characteristic)> {
    central.start_scan(ScanFilter::default()).await?;
    let deadline = Instant::now() + FIND_TIMEOUT;
    let peripheral = loop {
        let mut hit = None;
        for p in central.peripherals().await? {
            if p.address().to_string().eq_ignore_ascii_case(address) {
                hit = Some(p);
                break;
            }
        }
        if let Some(p) = hit {
            break p;
        }
        if Instant::now() >= deadline {
            let _ = central.stop_scan().await;
            return Err(anyhow!("{address} not seen (is the amp on, and not connected to something else?)"));
        }
        sleep(Duration::from_millis(500)).await;
    };
    let _ = central.stop_scan().await;

    timeout(Duration::from_secs(15), peripheral.connect())
        .await
        .context("connect timed out")??;
    peripheral.discover_services().await?;
    let ch = peripheral
        .characteristics()
        .into_iter()
        .find(|c| c.uuid == CHAR_UUID && c.service_uuid == SERVICE_UUID)
        .ok_or_else(|| anyhow!("FFE0/FFE1 serial service not found: is this a GPA100?"))?;
    if ch.properties.contains(CharPropFlags::NOTIFY) || ch.properties.contains(CharPropFlags::INDICATE) {
        peripheral.subscribe(&ch).await?;
    }
    Ok((peripheral, ch))
}

async fn write(p: &Peripheral, ch: &Characteristic, frame: &[u8]) -> Result<()> {
    let kind = if ch.properties.contains(CharPropFlags::WRITE_WITHOUT_RESPONSE) {
        WriteType::WithoutResponse
    } else {
        WriteType::WithResponse
    };
    p.write(ch, frame, kind).await?;
    Ok(())
}

async fn session(
    central: &Adapter,
    p: &Peripheral,
    ch: &Characteristic,
    cfg: &mut AmpConfig,
    shared: &Shared,
    rig: &mut watch::Receiver<RigState>,
    cmds: &mut mpsc::UnboundedReceiver<AmpCommand>,
) -> Result<SessionEnd> {
    let mut notifications = p.notifications().await?;
    let mut events = central.events().await?;
    let mut parser = FrameParser::default();
    let mut health = interval(Duration::from_secs(2));
    let mut last_hz: Option<u64> = None;
    let mut last_ptt = false;

    // Push the current frequency straight away, like the radio would.
    let initial = rig.borrow_and_update().clone();
    if let Some(hz) = initial.freq_hz {
        write(p, ch, &civ::frequency_frame(civ::CONTROLLER_ADDR, hz)).await?;
        last_hz = Some(hz);
        shared.lock().last_sent_hz = Some(hz);
    }

    loop {
        tokio::select! {
            n = notifications.next() => {
                let Some(n) = n else { return Ok(SessionEnd::Lost) };
                if n.uuid != CHAR_UUID {
                    continue;
                }
                for frame in parser.push(&n.value) {
                    let req = civ::parse_request(&frame);
                    tracing::debug!("amp -> {} ({req:?})", civ::hex(&frame));
                    match &req {
                        AmpRequest::Handshake { cmd: 0x63 } => {
                            shared.lock().amp_handshake = true;
                            shared.log("amp handshake complete");
                        }
                        AmpRequest::Unknown(f) => shared.log(format!("amp sent unknown frame {}", civ::hex(f))),
                        _ => {}
                    }
                    let state = rig.borrow().clone();
                    let ptt = cfg.report_ptt && state.ptt;
                    for reply in civ::replies(&req, state.freq_hz, ptt) {
                        tracing::debug!("amp <- {}", civ::hex(&reply));
                        write(p, ch, &reply).await?;
                    }
                }
            }
            changed = rig.changed() => {
                if changed.is_err() {
                    return Ok(SessionEnd::Shutdown);
                }
                let state = rig.borrow_and_update().clone();
                if let Some(hz) = state.freq_hz.filter(|hz| Some(*hz) != last_hz) {
                    write(p, ch, &civ::frequency_frame(civ::CONTROLLER_ADDR, hz)).await?;
                    last_hz = Some(hz);
                    shared.lock().last_sent_hz = Some(hz);
                }
                let ptt = cfg.report_ptt && state.ptt;
                if ptt != last_ptt {
                    write(p, ch, &civ::tx_state_frame(civ::CONTROLLER_ADDR, ptt)).await?;
                    last_ptt = ptt;
                }
            }
            ev = events.next() => {
                if let Some(CentralEvent::DeviceDisconnected(id)) = ev
                    && id == p.id() {
                        return Ok(SessionEnd::Lost);
                    }
            }
            _ = health.tick() => {
                if !p.is_connected().await.unwrap_or(false) {
                    return Ok(SessionEnd::Lost);
                }
            }
            cmd = cmds.recv() => match cmd {
                None => return Ok(SessionEnd::Shutdown),
                Some(AmpCommand::Disconnect) => return Ok(SessionEnd::UserDisconnect),
                Some(AmpCommand::Connect(addr)) => return Ok(SessionEnd::Switch(addr)),
                Some(AmpCommand::UpdateConfig(c)) => {
                    // Unkey the amp at once if PTT reporting was just turned off.
                    if last_ptt && !c.report_ptt {
                        write(p, ch, &civ::tx_state_frame(civ::CONTROLLER_ADDR, false)).await?;
                        last_ptt = false;
                    }
                    *cfg = c;
                }
                Some(AmpCommand::Scan) => shared.log("disconnect the amp before scanning"),
            },
        }
    }
}

/// Owns the Bluetooth link until the command channel closes.
pub async fn run(
    mut cfg: AmpConfig,
    shared: Shared,
    mut rig: watch::Receiver<RigState>,
    mut cmds: mpsc::UnboundedReceiver<AmpCommand>,
) {
    let central = match first_adapter().await {
        Ok(c) => c,
        Err(e) => {
            shared.log(format!("{e:#}"));
            shared.lock().amp = AmpLink::NoAdapter(format!("{e:#}"));
            return;
        }
    };
    let mut target = cfg.address.clone().filter(|_| cfg.auto_connect);

    loop {
        let Some(addr) = target.clone() else {
            shared.lock().amp = AmpLink::Idle;
            match cmds.recv().await {
                None => return,
                Some(AmpCommand::Scan) => {
                    if let Err(e) = scan(&central, &shared).await {
                        shared.log(format!("scan failed: {e:#}"));
                        shared.lock().amp = AmpLink::Idle;
                    }
                }
                Some(AmpCommand::Connect(a)) => target = Some(a),
                Some(AmpCommand::Disconnect) => {}
                Some(AmpCommand::UpdateConfig(c)) => cfg = c,
            }
            continue;
        };

        shared.lock().amp = AmpLink::Connecting(addr.clone());
        let end = match find_and_connect(&central, &addr).await {
            Ok((p, ch)) => {
                shared.log(format!("connected to amp {addr}"));
                {
                    let mut s = shared.lock();
                    s.amp = AmpLink::Connected(addr.clone());
                    s.amp_handshake = false;
                }
                let end = session(&central, &p, &ch, &mut cfg, &shared, &mut rig, &mut cmds).await;
                let _ = p.disconnect().await;
                {
                    let mut s = shared.lock();
                    s.amp_handshake = false;
                    s.last_sent_hz = None;
                }
                end.unwrap_or_else(|e| {
                    shared.log(format!("amp link error: {e:#}"));
                    SessionEnd::Lost
                })
            }
            Err(e) => {
                shared.log(format!("amp connect failed: {e:#}"));
                SessionEnd::Lost
            }
        };

        match end {
            SessionEnd::Shutdown => return,
            SessionEnd::UserDisconnect => {
                shared.log("amp disconnected");
                target = None;
            }
            SessionEnd::Switch(a) => target = Some(a),
            SessionEnd::Lost => {
                shared.lock().amp = AmpLink::Retrying(addr.clone());
                // Wait before retrying, but stay responsive to the GUI.
                tokio::select! {
                    _ = sleep(RETRY_DELAY) => {}
                    cmd = cmds.recv() => match cmd {
                        None => return,
                        Some(AmpCommand::Disconnect) => target = None,
                        Some(AmpCommand::Connect(a)) => target = Some(a),
                        Some(AmpCommand::UpdateConfig(c)) => cfg = c,
                        Some(AmpCommand::Scan) => {
                            target = None;
                            if let Err(e) = scan(&central, &shared).await {
                                shared.log(format!("scan failed: {e:#}"));
                            }
                        }
                    },
                }
            }
        }
    }
}
