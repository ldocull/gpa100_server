//! Hamlib rigctld: optionally start and supervise it (it owns the radio's
//! serial port), and poll it over TCP for frequency / PTT. Other apps
//! (WSJT-X, VarAC, ...) connect to the same rigctld port as "Hamlib NET rigctl".

use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval, timeout};

use crate::config::RigctldConfig;
use crate::state::{RigState, Shared};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// rigctld serves one request at a time on the radio's serial port, so while
/// WSJT-X, VarAC etc. are busy (or Hamlib is retrying the radio) a reply can
/// take several seconds. Only give up on the connection well past that.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
/// Replies slower than this are logged, to show how loaded rigctld is.
const SLOW_REPLY: Duration = Duration::from_secs(1);

pub enum RigCommand {
    /// Apply new settings: stop rigctld (if managed), then start again.
    Restart(RigctldConfig),
    Stop,
}

pub struct RigctldClient {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    /// Slow replies since the caller last took them, for the log.
    slow_replies: Vec<String>,
}

impl RigctldClient {
    pub async fn connect(host: &str, port: u16) -> Result<Self> {
        let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
            .await
            .context("timed out connecting to rigctld")??;
        stream.set_nodelay(true)?;
        let (r, w) = stream.into_split();
        Ok(Self { reader: BufReader::new(r), writer: w, slow_replies: Vec::new() })
    }

    pub fn take_slow_replies(&mut self) -> Vec<String> {
        std::mem::take(&mut self.slow_replies)
    }

    async fn command(&mut self, cmd: &str) -> Result<String> {
        let started = Instant::now();
        self.writer.write_all(format!("{cmd}\n").as_bytes()).await?;
        let mut line = String::new();
        let n = timeout(REPLY_TIMEOUT, self.reader.read_line(&mut line))
            .await
            .with_context(|| {
                format!("rigctld did not answer '{cmd}' within {} s", REPLY_TIMEOUT.as_secs())
            })??;
        let took = started.elapsed();
        if took >= SLOW_REPLY {
            self.slow_replies.push(format!("rigctld slow: '{cmd}' took {:.1} s", took.as_secs_f64()));
        }
        if n == 0 {
            bail!("rigctld closed the connection");
        }
        let line = line.trim();
        if let Some(code) = line.strip_prefix("RPRT ") {
            bail!("rigctld error {code} for '{cmd}'");
        }
        Ok(line.to_owned())
    }

    pub async fn get_freq(&mut self) -> Result<u64> {
        let s = self.command("f").await?;
        let hz: f64 = s.parse().with_context(|| format!("bad frequency '{s}'"))?;
        Ok(hz.round() as u64)
    }

    pub async fn get_ptt(&mut self) -> Result<bool> {
        Ok(self.command("t").await? != "0")
    }
}

fn spawn_rigctld(cfg: &RigctldConfig, shared: &Shared) -> Result<Child> {
    let program = crate::config::rigctld_program(&cfg.path);
    let mut cmd = Command::new(&program);
    cmd.arg("-m").arg(cfg.model.to_string());
    if !cfg.serial_port.trim().is_empty() {
        cmd.arg("-r").arg(cfg.serial_port.trim());
        cmd.arg("-s").arg(cfg.baud.to_string());
    }
    cmd.arg("-T").arg(&cfg.host).arg("-t").arg(cfg.port.to_string());
    cmd.args(cfg.extra_args.split_whitespace());
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    cmd.kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

    let mut child = cmd
        .spawn()
        .with_context(|| format!("could not start '{}' (is Hamlib installed?)", program.display()))?;
    if let Some(stderr) = child.stderr.take() {
        let shared = shared.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                shared.log(format!("rigctld: {line}"));
            }
        });
    }
    shared.log(format!(
        "started {} (model {}, {} @ {} baud, listening on {}:{})",
        program.display(),
        cfg.model,
        cfg.serial_port,
        cfg.baud,
        cfg.host,
        cfg.port
    ));
    Ok(child)
}

async fn stop_child(child: &mut Option<Child>, shared: &Shared) {
    if let Some(mut c) = child.take() {
        let _ = c.kill().await;
        shared.log("stopped rigctld");
    }
    shared.lock().rigctld_running = false;
}

fn publish(state: RigState, shared: &Shared, tx: &watch::Sender<RigState>) {
    shared.lock().rig = state.clone();
    tx.send_if_modified(|cur| {
        let changed = *cur != state;
        *cur = state;
        changed
    });
}

/// While PTT is reported, it is read on every poll so the amp hears about TX
/// quickly; the frequency (which rarely changes) is read only this often.
const FREQ_POLL_WITH_PTT: Duration = Duration::from_millis(500);

/// Whether this poll should read the frequency. Without PTT reporting it is
/// the only thing read, so it is read every poll.
fn freq_due(want_ptt: bool, now: Instant, next_freq_poll: Instant, last_freq: Option<u64>) -> bool {
    !want_ptt || last_freq.is_none() || now >= next_freq_poll
}

/// Supervises rigctld and polls it until the command channel closes.
pub async fn run(
    mut cfg: RigctldConfig,
    report_ptt: watch::Receiver<bool>,
    shared: Shared,
    tx: watch::Sender<RigState>,
    mut cmds: mpsc::UnboundedReceiver<RigCommand>,
) {
    let mut child: Option<Child> = None;
    let mut client: Option<RigctldClient> = None;
    let mut stopped = false;
    let mut next_attempt = Instant::now();
    let mut last_error = String::new();
    // Last frequency read on this connection, and when to read it again.
    let mut last_freq: Option<u64> = None;
    let mut next_freq_poll = Instant::now();
    let mut ticker = interval(Duration::from_millis(cfg.poll_ms.max(50)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            cmd = cmds.recv() => {
                stop_child(&mut child, &shared).await;
                client = None;
                last_freq = None;
                publish(RigState::default(), &shared, &tx);
                match cmd {
                    None => return,
                    Some(RigCommand::Stop) => stopped = true,
                    Some(RigCommand::Restart(new_cfg)) => {
                        cfg = new_cfg;
                        stopped = false;
                        last_error.clear();
                        next_attempt = Instant::now();
                        ticker = interval(Duration::from_millis(cfg.poll_ms.max(50)));
                        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
                    }
                }
            }
            _ = ticker.tick() => {
                if stopped {
                    continue;
                }
                let now = Instant::now();

                if cfg.manage {
                    if let Some(c) = child.as_mut()
                        && let Ok(Some(status)) = c.try_wait() {
                            shared.log(format!("rigctld exited ({status}); restarting in 3 s"));
                            child = None;
                            client = None;
                            last_freq = None;
                            shared.lock().rigctld_running = false;
                            publish(RigState::default(), &shared, &tx);
                            next_attempt = now + Duration::from_secs(3);
                        }
                    if child.is_none() && now >= next_attempt {
                        match spawn_rigctld(&cfg, &shared) {
                            Ok(c) => {
                                child = Some(c);
                                shared.lock().rigctld_running = true;
                                // Give rigctld a moment to open the port and listen.
                                next_attempt = now + Duration::from_millis(750);
                            }
                            Err(e) => {
                                shared.log(format!("{e:#}"));
                                next_attempt = now + Duration::from_secs(10);
                            }
                        }
                        continue;
                    }
                }

                if client.is_none() {
                    if now < next_attempt {
                        continue;
                    }
                    match RigctldClient::connect(&cfg.host, cfg.port).await {
                        Ok(c) => {
                            shared.log(format!("connected to rigctld at {}:{}", cfg.host, cfg.port));
                            last_error.clear();
                            client = Some(c);
                        }
                        Err(e) => {
                            let msg = format!("rigctld not reachable at {}:{}: {e:#}", cfg.host, cfg.port);
                            if msg != last_error {
                                shared.log(&msg);
                                last_error = msg;
                            }
                            next_attempt = now + Duration::from_secs(2);
                            continue;
                        }
                    }
                }

                let Some(c) = client.as_mut() else { continue };
                let want_ptt = *report_ptt.borrow();
                let read_freq = freq_due(want_ptt, now, next_freq_poll, last_freq);
                let polled = async {
                    let freq = if read_freq { c.get_freq().await? } else { last_freq.unwrap_or_default() };
                    let ptt = if want_ptt { c.get_ptt().await? } else { false };
                    anyhow::Ok(RigState { connected: true, freq_hz: Some(freq), ptt })
                }
                .await;
                if let Ok(state) = &polled
                    && read_freq {
                        last_freq = state.freq_hz;
                        next_freq_poll = now + FREQ_POLL_WITH_PTT;
                    }
                for msg in c.take_slow_replies() {
                    shared.log(msg);
                }
                match polled {
                    Ok(state) => publish(state, &shared, &tx),
                    Err(e) => {
                        shared.log(format!("rigctld poll failed: {e:#}"));
                        client = None;
                        last_freq = None;
                        publish(RigState::default(), &shared, &tx);
                        next_attempt = now + Duration::from_secs(2);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn freq_poll_schedule() {
        let now = Instant::now();
        let later = now + Duration::from_millis(100);
        // No PTT reporting: frequency every poll.
        assert!(freq_due(false, now, later, Some(7_074_000)));
        // PTT reporting: frequency when unknown or due, otherwise skipped.
        assert!(freq_due(true, now, later, None));
        assert!(!freq_due(true, now, later, Some(7_074_000)));
        assert!(freq_due(true, later, later, Some(7_074_000)));
    }

    /// A fake rigctld that answers `f` and `t` like the real one.
    #[tokio::test]
    async fn client_reads_freq_and_ptt() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let (r, mut w) = sock.into_split();
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(cmd)) = lines.next_line().await {
                let reply = match cmd.as_str() {
                    "f" => "14074000\n",
                    "t" => "1\n",
                    _ => "RPRT -1\n",
                };
                w.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let mut c = RigctldClient::connect("127.0.0.1", port).await.unwrap();
        assert_eq!(c.get_freq().await.unwrap(), 14_074_000);
        assert!(c.get_ptt().await.unwrap());
        assert!(c.command("x").await.is_err());
    }
}
