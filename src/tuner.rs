//! Bluetooth LE link to the ATU-100 tuner with the ESP32 module.
//!
//! The module offers the same serial bridge as the GPA100 (service 0xFFE0,
//! characteristic 0xFFE1) and takes the same CI-V frequency frames, so it can
//! set the saved L/C for a band before the radio transmits. Its own commands
//! (STATUS, TUNE, ...) share the characteristic as plain text lines. It
//! advertises as "ATU-100" plus an optional callsign.
//!
//! This task has its own scanner and its own link, so the amp and the tuner
//! come and go without waiting for each other. The module serves one client,
//! and the newest one wins: another program that connects to it (the ATU-100
//! Panel over Bluetooth) takes the link away from us.

use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use btleplug::api::{Central, CentralEvent, CharPropFlags, Characteristic, Peripheral as _, ScanFilter, WriteType};
use btleplug::platform::{Adapter, Peripheral};
use futures::{Stream, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, timeout};

use crate::amp::{CHAR_UUID, SERVICE_UUID, first_adapter};
use crate::civ::{self, AmpRequest};
use crate::config::TunerConfig;
use crate::state::{FoundDevice, RigState, Shared, TunerLink, TunerStatus};

/// Every name the tuner advertises starts with this. The GPA100 advertises
/// the same service, so the name tells the two apart.
const NAME_PREFIX: &str = "ATU";

const SCAN_TIME: Duration = Duration::from_secs(6);
const FIND_TIMEOUT: Duration = Duration::from_secs(12);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Between tries while the tuner can't be found.
const RETRY_DELAY: Duration = Duration::from_secs(5);
/// After a working link drops. The tuner keeps advertising, so it can be had
/// back at once.
const QUICK_RETRY: Duration = Duration::from_millis(500);
/// A link shorter than this counts as a bad one...
const SHORT_LINK: Duration = Duration::from_secs(20);
/// ...and after this many in a row, stop hurrying: another program is
/// probably taking the tuner back each time.
const MAX_SHORT_LINKS: u32 = 3;
/// Ask for STATUS this often, on top of the lines sent on every change.
const REFRESH: Duration = Duration::from_secs(5);
/// With STATUS asked for every [`REFRESH`], silence this long means the link is dead.
const SILENCE: Duration = Duration::from_secs(20);
/// Largest write that fits before any MTU exchange (23 - 3).
const CHUNK: usize = 20;
const MAX_LINE: usize = 512;

pub enum TunerCommand {
    Scan,
    Connect(String),
    Disconnect,
    /// A text command for the tuner, e.g. `TUNE`.
    Send(&'static str),
}

/// Whether an advertised name is the tuner's (and so not the amp's).
pub fn is_tuner_name(name: Option<&str>) -> bool {
    name.is_some_and(|n| n.get(..NAME_PREFIX.len()).is_some_and(|p| p.eq_ignore_ascii_case(NAME_PREFIX)))
}

/// What the tuner sends: CI-V frames (`FE ... FD`) and text lines, mixed.
#[derive(Debug, PartialEq, Eq)]
enum Item {
    Frame(Vec<u8>),
    Line(String),
}

/// Splits the notification byte stream into frames and lines, either of which
/// may be spread over several notifications.
#[derive(Default)]
struct Splitter {
    buf: Vec<u8>,
}

impl Splitter {
    fn push(&mut self, data: &[u8]) -> Vec<Item> {
        let mut out = Vec::new();
        for &b in data {
            let in_frame = self.buf.first() == Some(&civ::PREAMBLE);
            if in_frame {
                self.buf.push(b);
                if b == civ::EOM {
                    out.push(Item::Frame(std::mem::take(&mut self.buf)));
                }
            } else if b == civ::PREAMBLE {
                // Text never contains this byte: an unfinished line is lost.
                self.buf.clear();
                self.buf.push(b);
            } else if b == b'\n' || b == b'\r' {
                let line = std::mem::take(&mut self.buf);
                if !line.is_empty() {
                    out.push(Item::Line(String::from_utf8_lossy(&line).trim().to_owned()));
                }
            } else {
                self.buf.push(b);
            }
            if self.buf.len() > MAX_LINE {
                self.buf.clear();
            }
        }
        out
    }
}

/// Reads a `STATUS key=value ...` line; unknown keys are ignored.
fn parse_status(line: &str) -> Option<TunerStatus> {
    let rest = line.strip_prefix("STATUS ")?;
    let mut st = TunerStatus::default();
    for (key, value) in rest.split_whitespace().filter_map(|kv| kv.split_once('=')) {
        let on = value == "1";
        match key {
            "tuner" => st.online = on,
            "swr" => st.swr = value.parse().ok(),
            "power" => st.power_w = value.parse().ok(),
            "l_uh" => st.l_uh = value.parse().ok(),
            "c_pf" => st.c_pf = value.parse().ok(),
            "auto" => st.auto = on,
            "bypass" => st.bypass = on,
            "tuning" => st.tuning = on,
            "overload" => st.overload = on,
            "band" => st.band = (value != "none").then(|| value.to_owned()),
            "saved" => {
                st.saved_bands =
                    value.split(',').filter(|b| !b.is_empty() && *b != "none").map(str::to_owned).collect();
            }
            _ => {}
        }
    }
    Some(st)
}

enum LinkEvent {
    Data(Vec<u8>),
    Down(&'static str),
}

/// The open link, as far as [`session`] is concerned. A trait so the tests can
/// stand in for the tuner.
trait Port {
    fn write(&self, data: &[u8]) -> impl Future<Output = Result<()>> + Send;
    fn is_connected(&self) -> impl Future<Output = bool> + Send;
}

struct BlePort {
    peripheral: Peripheral,
    ch: Characteristic,
}

impl Port for BlePort {
    async fn write(&self, data: &[u8]) -> Result<()> {
        let kind = if self.ch.properties.contains(CharPropFlags::WRITE_WITHOUT_RESPONSE) {
            WriteType::WithoutResponse
        } else {
            WriteType::WithResponse
        };
        for part in data.chunks(CHUNK) {
            timeout(WRITE_TIMEOUT, self.peripheral.write(&self.ch, part, kind))
                .await
                .context("write timed out")??;
        }
        Ok(())
    }

    async fn is_connected(&self) -> bool {
        self.peripheral.is_connected().await.unwrap_or(false)
    }
}

enum SessionEnd {
    Lost(String),
    UserDisconnect,
    Switch(String),
    Shutdown,
}

async fn send_line(port: &impl Port, line: &str) -> Result<()> {
    tracing::debug!("tuner <- {line}");
    port.write(format!("{line}\n").as_bytes()).await
}

async fn send_freq(port: &impl Port, shared: &Shared, hz: u64) -> Result<()> {
    port.write(&civ::frequency_frame(civ::CONTROLLER_ADDR, hz)).await?;
    shared.lock().tuner_sent_hz = Some(hz);
    Ok(())
}

fn on_line(line: &str, shared: &Shared) {
    tracing::debug!("tuner -> {line}");
    if let Some(status) = parse_status(line) {
        let was_online = {
            let mut s = shared.lock();
            let was = s.tuner_status.as_ref().map(|t| t.online);
            s.tuner_status = Some(status.clone());
            was
        };
        if was_online != Some(status.online) {
            shared.log(if status.online {
                "the tuner is talking to its Bluetooth module"
            } else {
                "the Bluetooth module is up, but the tuner itself is not answering it"
            });
        }
    } else if line != "OK" && !line.starts_with("OK ") {
        // Errors, and the greeting that says how the module last restarted.
        shared.log(format!("tuner: {line}"));
    }
}

/// One open link, until it drops or the GUI ends it.
async fn session<P: Port>(
    port: &P,
    events: impl Stream<Item = LinkEvent>,
    shared: &Shared,
    rig: &mut watch::Receiver<RigState>,
    cmds: &mut mpsc::UnboundedReceiver<TunerCommand>,
) -> Result<SessionEnd> {
    let mut events = std::pin::pin!(events);
    let mut splitter = Splitter::default();
    let mut refresh = interval(REFRESH);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut health = interval(Duration::from_secs(1));
    health.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Windows now and then says "not connected" for a moment: count seconds.
    let mut not_connected = 0;
    let mut last_heard = Instant::now();

    send_line(port, "WATCH ON").await?;
    // Tell it where the radio is straight away.
    let mut last_hz = rig.borrow_and_update().freq_hz;
    if let Some(hz) = last_hz {
        send_freq(port, shared, hz).await?;
    }

    loop {
        tokio::select! {
            ev = events.next() => {
                let data = match ev {
                    None => return Ok(SessionEnd::Lost("notifications stopped".into())),
                    Some(LinkEvent::Down(why)) => return Ok(SessionEnd::Lost(why.into())),
                    Some(LinkEvent::Data(data)) => data,
                };
                last_heard = Instant::now();
                for item in splitter.push(&data) {
                    match item {
                        Item::Line(line) => on_line(&line, shared),
                        // The tuner asks every few seconds. It saves new tunes only
                        // while it keeps hearing the frequency.
                        Item::Frame(frame) => {
                            let hz = rig.borrow().freq_hz;
                            if matches!(civ::parse_request(&frame), AmpRequest::ReadFrequency { .. })
                                && let Some(hz) = hz {
                                    send_freq(port, shared, hz).await?;
                                }
                        }
                    }
                }
            }
            changed = rig.changed() => {
                if changed.is_err() {
                    return Ok(SessionEnd::Shutdown);
                }
                let hz = rig.borrow_and_update().freq_hz;
                if let Some(hz) = hz.filter(|hz| Some(*hz) != last_hz) {
                    send_freq(port, shared, hz).await?;
                    last_hz = Some(hz);
                }
            }
            _ = refresh.tick() => send_line(port, "STATUS").await?,
            _ = health.tick() => {
                not_connected = if port.is_connected().await { 0 } else { not_connected + 1 };
                if not_connected >= 3 {
                    return Ok(SessionEnd::Lost("not connected for 3 s".into()));
                }
                if last_heard.elapsed() > SILENCE {
                    return Ok(SessionEnd::Lost(format!("nothing heard for {} s", SILENCE.as_secs())));
                }
            }
            cmd = cmds.recv() => match cmd {
                None => return Ok(SessionEnd::Shutdown),
                Some(TunerCommand::Disconnect) => return Ok(SessionEnd::UserDisconnect),
                Some(TunerCommand::Connect(addr)) => return Ok(SessionEnd::Switch(addr)),
                Some(TunerCommand::Send(line)) => {
                    shared.log(format!("sent to the tuner: {line}"));
                    send_line(port, line).await?;
                }
                Some(TunerCommand::Scan) => shared.log("disconnect the tuner before scanning"),
            },
        }
    }
}

async fn scan(central: &Adapter, shared: &Shared) -> Result<()> {
    shared.lock().tuner = TunerLink::Scanning;
    central.start_scan(ScanFilter::default()).await?;
    sleep(SCAN_TIME).await;
    let _ = central.stop_scan().await;
    let mut found = Vec::new();
    for p in central.peripherals().await? {
        if let Ok(Some(props)) = p.properties().await
            && is_tuner_name(props.local_name.as_deref()) {
                found.push(FoundDevice {
                    address: props.address.to_string(),
                    name: props.local_name,
                    rssi: props.rssi,
                    likely_amp: false,
                });
            }
    }
    found.sort_by_key(|d| -i32::from(d.rssi.unwrap_or(-127)));
    shared.log(match found.len() {
        0 => "no ATU-100 found over Bluetooth (is it on, with the Bluetooth firmware?)".to_owned(),
        n => format!("scan found {n} ATU-100 tuner(s)"),
    });
    shared.lock().tuner_devices = found;
    Ok(())
}

async fn find(central: &Adapter, address: &str) -> Result<Peripheral> {
    central.start_scan(ScanFilter::default()).await?;
    let deadline = Instant::now() + FIND_TIMEOUT;
    loop {
        for p in central.peripherals().await? {
            if p.address().to_string().eq_ignore_ascii_case(address) {
                return Ok(p);
            }
        }
        if Instant::now() >= deadline {
            bail!("{address} not seen (is the tuner on, with the Bluetooth firmware?)");
        }
        sleep(Duration::from_millis(500)).await;
    }
}

async fn open(p: &Peripheral) -> Result<Characteristic> {
    timeout(CONNECT_TIMEOUT, async {
        p.connect().await?;
        p.discover_services().await?;
        let ch = p
            .characteristics()
            .into_iter()
            .find(|c| c.uuid == CHAR_UUID && c.service_uuid == SERVICE_UUID)
            .ok_or_else(|| anyhow!("FFE0/FFE1 serial service not found: is this an ATU-100?"))?;
        Ok(ch)
    })
    .await
    .context("connect timed out")?
}

/// Connects and runs one session. `known` is the tuner found last time: it is
/// tried first, without a scan, and kept for the next time.
/// Also returns how long the link was up, if it came up.
async fn link(
    central: &Adapter,
    address: &str,
    known: &mut Option<Peripheral>,
    shared: &Shared,
    rig: &mut watch::Receiver<RigState>,
    cmds: &mut mpsc::UnboundedReceiver<TunerCommand>,
) -> (SessionEnd, Option<Duration>) {
    let connecting = async {
        if let Some(p) = known.as_ref()
            && let Ok(ch) = open(p).await {
                return Ok((p.clone(), ch));
            }
        *known = None;
        let found = find(central, address).await;
        let _ = central.stop_scan().await;
        let p = known.insert(found?);
        let ch = open(p).await?;
        anyhow::Ok((p.clone(), ch))
    };
    // Finding it can take a while; don't make the Disconnect button wait.
    let connected = tokio::select! {
        r = connecting => r.map_err(|e| SessionEnd::Lost(format!("{e:#}"))),
        end = interrupted(shared, cmds) => Err(end),
    };
    let (peripheral, ch) = match connected {
        Ok(c) => c,
        Err(end) => {
            let _ = central.stop_scan().await;
            if let Some(p) = known.as_ref() {
                let _ = p.disconnect().await;
            }
            return (end, None);
        }
    };

    let since = Instant::now();
    let port = BlePort { peripheral, ch };
    let result = async {
        let p = &port.peripheral;
        // Listen before subscribing, so the greeting isn't missed.
        let notes = p.notifications().await?;
        let central_events = central.events().await?;
        timeout(CONNECT_TIMEOUT, p.subscribe(&port.ch)).await.context("subscribe timed out")??;
        let id = p.id();
        let notes = notes.filter_map(|n| async move { (n.uuid == CHAR_UUID).then_some(LinkEvent::Data(n.value)) });
        let drops = central_events.filter_map(move |ev| {
            let ours = matches!(ev, CentralEvent::DeviceDisconnected(d) if d == id);
            async move { ours.then_some(LinkEvent::Down("the system reported a disconnect")) }
        });
        // The merged stream ends only when both do, so mark the end of the notes.
        let notes = notes.chain(futures::stream::iter([LinkEvent::Down("notifications stopped")]));
        shared.log(format!("connected to tuner {address}"));
        shared.lock().tuner = TunerLink::Connected(address.to_owned());
        session(&port, futures::stream::select(notes, drops), shared, rig, cmds).await
    }
    .await;
    let _ = timeout(WRITE_TIMEOUT, port.peripheral.disconnect()).await;
    (result.unwrap_or_else(|e| SessionEnd::Lost(format!("{e:#}"))), Some(since.elapsed()))
}

/// Handles GUI commands while there is no link; returns when one ends the attempt.
async fn interrupted(shared: &Shared, cmds: &mut mpsc::UnboundedReceiver<TunerCommand>) -> SessionEnd {
    loop {
        match cmds.recv().await {
            None => return SessionEnd::Shutdown,
            Some(TunerCommand::Disconnect) => return SessionEnd::UserDisconnect,
            Some(TunerCommand::Connect(addr)) => return SessionEnd::Switch(addr),
            Some(TunerCommand::Send(line)) => shared.log(format!("{line} not sent: the tuner is not connected")),
            Some(TunerCommand::Scan) => shared.log("disconnect the tuner before scanning"),
        }
    }
}

/// How long to wait before the next try, and the new count of short links in a row.
fn retry_delay(up: Option<Duration>, short_links: u32) -> (Duration, u32) {
    match up {
        None => (RETRY_DELAY, short_links),
        Some(up) if up >= SHORT_LINK => (QUICK_RETRY, 0),
        Some(_) if short_links + 1 < MAX_SHORT_LINKS => (QUICK_RETRY, short_links + 1),
        Some(_) => (RETRY_DELAY, short_links + 1),
    }
}

/// Owns the tuner's Bluetooth link until the command channel closes.
pub async fn run(
    cfg: TunerConfig,
    shared: Shared,
    mut rig: watch::Receiver<RigState>,
    mut cmds: mpsc::UnboundedReceiver<TunerCommand>,
) {
    let central = match first_adapter().await {
        Ok(c) => c,
        Err(e) => {
            // The amp task logs the same problem.
            shared.lock().tuner = TunerLink::NoAdapter(format!("{e:#}"));
            return;
        }
    };
    let mut target = cfg.address.filter(|_| cfg.auto_connect);
    let mut known: Option<Peripheral> = None;
    let mut short_links = 0;
    // The last failure, so a tuner that is switched off is logged once.
    let mut last_error = String::new();

    loop {
        let Some(addr) = target.clone() else {
            shared.lock().tuner = TunerLink::Idle;
            match cmds.recv().await {
                None => return,
                Some(TunerCommand::Scan) => {
                    if let Err(e) = scan(&central, &shared).await {
                        shared.log(format!("tuner scan failed: {e:#}"));
                    }
                }
                Some(TunerCommand::Connect(a)) => target = Some(a),
                Some(TunerCommand::Disconnect | TunerCommand::Send(_)) => {}
            }
            continue;
        };

        shared.lock().tuner = TunerLink::Connecting(addr.clone());
        let (end, up) = link(&central, &addr, &mut known, &shared, &mut rig, &mut cmds).await;
        {
            let mut s = shared.lock();
            s.tuner_status = None;
            s.tuner_sent_hz = None;
        }
        let end = match end {
            SessionEnd::Lost(why) => {
                match up {
                    Some(up) => {
                        shared.log(format!("tuner link lost after {} s ({why})", up.as_secs()));
                        last_error.clear();
                    }
                    None if why != last_error => {
                        shared.log(format!("tuner connect failed: {why}; still trying"));
                        last_error = why;
                    }
                    None => {}
                }
                let delay;
                (delay, short_links) = retry_delay(up, short_links);
                if up.is_some() && short_links == MAX_SHORT_LINKS {
                    shared.log(
                        "the tuner link keeps dropping: the signal is weak, or another program \
                         (the ATU-100 Panel over Bluetooth) is also connecting to the tuner",
                    );
                }
                shared.lock().tuner = TunerLink::Retrying(addr.clone());
                tokio::select! {
                    _ = sleep(delay) => continue,
                    end = interrupted(&shared, &mut cmds) => end,
                }
            }
            end => end,
        };
        short_links = 0;
        last_error.clear();
        match end {
            SessionEnd::Shutdown => return,
            SessionEnd::UserDisconnect => {
                shared.log("tuner disconnected");
                target = None;
            }
            SessionEnd::Switch(a) => {
                if !a.eq_ignore_ascii_case(&addr) {
                    known = None;
                }
                target = Some(a);
            }
            SessionEnd::Lost(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const POLL: [u8; 6] = [0xFE, 0xFE, 0xA4, 0xE0, 0x03, 0xFD];

    #[test]
    fn tuner_names() {
        assert!(is_tuner_name(Some("ATU-100 WR9R")));
        assert!(is_tuner_name(Some("ATU-100")));
        assert!(!is_tuner_name(Some("XG_GPA100")));
        assert!(!is_tuner_name(Some("AT")));
        assert!(!is_tuner_name(None)); // the amp may advertise no name
    }

    #[test]
    fn splits_text_and_frames() {
        let mut s = Splitter::default();
        assert_eq!(s.push(b"STATUS modu"), []);
        assert_eq!(s.push(b"le=1\r\n"), [Item::Line("STATUS module=1".into())]);
        let mut data = POLL.to_vec();
        data.extend_from_slice(b"OK\r\n");
        assert_eq!(s.push(&data[..3]), []);
        assert_eq!(s.push(&data[3..]), [Item::Frame(POLL.to_vec()), Item::Line("OK".into())]);
        assert_eq!(s.push(&[b'x'; MAX_LINE + 1]), []);
        assert!(s.buf.is_empty());
    }

    #[test]
    fn status_lines() {
        let s = parse_status(
            "STATUS module=1 tuner=1 swr=1.25 power=12.3 l_uh=1.20 c_pf=100 ind=5 cap=12 sw=1 auto=1 bypass=0 \
             tuning=0 overload=0 freq=14074000 band=20m saved=40m,20m tx=0",
        )
        .unwrap();
        assert!(s.online && s.auto && !s.bypass && !s.overload);
        assert_eq!((s.swr, s.power_w, s.l_uh, s.c_pf), (Some(1.25), Some(12.3), Some(1.2), Some(100.0)));
        assert_eq!(s.band.as_deref(), Some("20m"));
        assert_eq!(s.saved_bands, ["40m", "20m"]);

        let s = parse_status("STATUS module=1 tuner=0 freq=0 band=none saved=none tx=0").unwrap();
        assert_eq!(s, TunerStatus::default());
        assert_eq!(parse_status("OK"), None);
    }

    #[test]
    fn hurries_back_unless_the_link_keeps_dropping() {
        let short = Some(Duration::from_secs(2));
        assert_eq!(retry_delay(None, 0), (RETRY_DELAY, 0));
        assert_eq!(retry_delay(short, 0), (QUICK_RETRY, 1));
        assert_eq!(retry_delay(short, 1), (QUICK_RETRY, 2));
        assert_eq!(retry_delay(short, 2), (RETRY_DELAY, 3));
        assert_eq!(retry_delay(Some(Duration::from_secs(90)), 5), (QUICK_RETRY, 0));
    }

    /// Records what is written, in place of the tuner.
    #[derive(Default)]
    struct FakeTuner(Mutex<Vec<Vec<u8>>>);

    impl FakeTuner {
        /// Everything written since the last call, STATUS requests aside.
        fn take(&self) -> Vec<Vec<u8>> {
            let mut w = std::mem::take(&mut *self.0.lock().unwrap());
            w.retain(|d| d != b"STATUS\n");
            w
        }
    }

    impl Port for FakeTuner {
        async fn write(&self, data: &[u8]) -> Result<()> {
            self.0.lock().unwrap().push(data.to_vec());
            Ok(())
        }
        async fn is_connected(&self) -> bool {
            true
        }
    }

    fn radio(hz: u64) -> RigState {
        RigState { connected: true, freq_hz: Some(hz), ptt: false }
    }

    fn frame(hz: u64) -> Vec<u8> {
        civ::frequency_frame(0xE0, hz)
    }

    #[tokio::test(start_paused = true)]
    async fn follows_the_radio_and_carries_commands() {
        let port = FakeTuner::default();
        let shared = Shared::default();
        let (rig_tx, mut rig) = watch::channel(radio(7_074_000));
        let (cmd_tx, mut cmds) = mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = futures::channel::mpsc::unbounded();
        let pause = || sleep(Duration::from_millis(10));

        let script = async {
            pause().await;
            assert_eq!(port.take(), [b"WATCH ON\n".to_vec(), frame(7_074_000)]);
            // A band change goes out at once; a PTT change alone does not repeat it.
            rig_tx.send_replace(radio(14_074_000));
            pause().await;
            assert_eq!(port.take(), [frame(14_074_000)]);
            rig_tx.send_replace(RigState { ptt: true, ..radio(14_074_000) });
            pause().await;
            assert!(port.take().is_empty());
            // The tuner's own poll is answered, except while the radio is unknown.
            ev_tx.unbounded_send(LinkEvent::Data(POLL.to_vec())).unwrap();
            pause().await;
            assert_eq!(port.take(), [frame(14_074_000)]);
            rig_tx.send_replace(RigState::default());
            ev_tx.unbounded_send(LinkEvent::Data(POLL.to_vec())).unwrap();
            pause().await;
            assert!(port.take().is_empty());
            // Status reaches the panel, commands reach the tuner.
            ev_tx.unbounded_send(LinkEvent::Data(b"STATUS module=1 tuner=1 swr=1.10\r\n".to_vec())).unwrap();
            cmd_tx.send(TunerCommand::Send("TUNE")).unwrap();
            pause().await;
            assert_eq!(shared.lock().tuner_status.as_ref().unwrap().swr, Some(1.1));
            assert_eq!(port.take(), [b"TUNE\n".to_vec()]);
            ev_tx.unbounded_send(LinkEvent::Down("gone")).unwrap();
        };
        let (end, ()) = tokio::join!(session(&port, ev_rx, &shared, &mut rig, &mut cmds), script);
        assert!(matches!(end.unwrap(), SessionEnd::Lost(why) if why == "gone"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_link_is_given_up() {
        let shared = Shared::default();
        let (_rig_tx, mut rig) = watch::channel(RigState::default());
        let (_cmd_tx, mut cmds) = mpsc::unbounded_channel();
        let started = Instant::now();
        let end = session(&FakeTuner::default(), futures::stream::pending(), &shared, &mut rig, &mut cmds).await;
        assert!(matches!(end.unwrap(), SessionEnd::Lost(_)));
        assert!(started.elapsed() < SILENCE + Duration::from_secs(3));
    }
}
