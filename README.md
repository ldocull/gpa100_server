# GPA100 Server

Makes a **Xiegu GPA100** HF amplifier follow your radio's band over the amp's
built-in Bluetooth. Hamlib `rigctld` owns the radio's serial port, so WSJT-X,
VarAC, and other apps can share the radio at the same time.

It can also drive an **ATU-100** antenna tuner fitted with the
[ESP32 module](https://github.com/ldocull/atu100-esp32), over a second
Bluetooth link, at the same time as the amp.

Runs on Windows and Linux.

<img width="422" height="482" alt="GPA100 Server window" src="docs/screenshot.png" />

```
radio ──serial──> rigctld ──TCP :4532──> WSJT-X, VarAC, ...
                     │
                     └──TCP──> GPA100 Server ──Bluetooth──> GPA100 (band follows the radio)
                                            └──Bluetooth──> ATU-100 (saved L/C follows the radio)
```

## Features

- Polls the radio's frequency through rigctld and sends it to the GPA100 over
  Bluetooth LE. The amp selects the matching band.
- Starts and supervises `rigctld` for you, or connects to one that is already
  running.
- Pick the Hamlib rig model and serial port from lists.
- Sends the same frequency to an ATU-100 tuner, shows its SWR, power and L/C,
  and has Tune, Bypass and Auto buttons for it.
- Reconnects to the amp, the tuner and rigctld automatically, each on its own.
- Light, dark, and system themes.

## Download

Get the latest build from the
[Releases](https://github.com/ldocull/gpa100_server/releases) page:

- **Windows (recommended)**: `gpa100_server-setup-x86_64.exe`. Run it and
  accept the one Windows (UAC) prompt. It installs everything the app needs:
  - GPA100 Server in `C:\Program Files\GPA100 Server`, with a Start menu
    shortcut (and a desktop one if you like).
  - Its own copy of the latest **Hamlib**, so you don't need to install Hamlib
    or set PATH. Another Hamlib you already have (or WSJT-X's) is left alone.
  - The Microsoft **Visual C++ runtime**, only if it is missing.
  - Optionally, a Windows Firewall rule so apps on *other* PCs on your home
    network can reach rigctld. Leave it off if everything runs on one PC.

  The app itself always runs as your normal user: don't use *Run as
  administrator*. Upgrading is just running a newer setup; your settings are
  kept. Uninstall from **Settings > Apps**.
- **Windows (portable)**: `gpa100_server-windows-x86_64.zip`. Unzip it into a
  folder you own (for example in Documents, not the root of `C:\`) and run
  `gpa100_server.exe`. You need to install Hamlib yourself (below).
- **Linux**: `gpa100_server-linux-x86_64.tar.gz`. Extract it and run `./gpa100_server`.
  You need BlueZ (`bluetoothd`) running, and your user must be in the
  `dialout` group to open the radio's serial port.

## Setup

### 1. Install Hamlib

The app runs Hamlib's `rigctld`.

- **Windows installer**: nothing to do, Hamlib comes with it. Leave
  **rigctld path** set to `rigctld` to use that copy, or enter the full path of
  another `rigctld.exe`.
- **Windows zip**: download `hamlib-w64-x.y.z.zip` (or the `.exe` installer) from
  [Hamlib releases](https://github.com/Hamlib/Hamlib/releases). Put its `bin`
  folder on your PATH, or enter the full path to `rigctld.exe` in the app.
- **Linux**: `sudo apt install libhamlib-utils` (Debian/Ubuntu), or your
  distribution's equivalent.

### 2. Prepare the GPA100's Bluetooth

These steps follow the GPA100 operation manual (Bluetooth module function on
page 12, and Appendix 5).

1. **Turn Bluetooth on.** Short-press the **BT** button on the front panel. The
   BT light **flashes**: Bluetooth is on and waiting for a connection.
2. **Check the amp's Bluetooth details (optional).** Long-press **BT** (about
   2 seconds). The screen shows the Bluetooth name (**`XG_GPA100`**), its MAC
   address, and the connection status.
3. **Select the Bluetooth channel.** The amp starts on the **ACC** channel by
   default, so you have to switch it by hand:
   - Make sure the amp is in **automatic** mode. Short-press **AUTO** until
     **[A]** shows in the lower-left corner of the screen.
   - Long-press **AUTO** to open the channel selection screen.
   - Move the cursor to **BLUETOOTH** with the buttons under the display,
     press **OK**, then **EXIT**.

   The amp remembers this setting when it is powered off.
4. **Disconnect anything else.** The amp accepts one Bluetooth connection at a
   time and stops advertising while connected. Disconnect any IC-705 or phone
   app first.

The manual pairs the IC-705 with PIN **0000**. This app connects without
pairing. If your system insists on pairing, use PIN `0000`.

### 3. Configure GPA100 Server

1. Start the app and open **rigctld settings**.
2. Choose your **Rig model** (type in the filter box, e.g. `KX3`), the radio's
   **Serial port**, and the **Baud** rate set in the radio's menu.
3. Click **Test connection**. The app asks the radio for its frequency and
   shows the answer. If the radio answers only with handshake off, click the
   button that appears to turn on **USB-serial cable (no handshake)**. See
   [Radio doesn't answer](#radio-doesnt-answer-timeouts) if it fails.
4. Click **Apply & restart**. The status should show **rigctld running** and
   **polling**, and the radio's frequency appears at the top.
5. Under **Amplifier (Bluetooth)**, click **Scan**. The GPA100 is listed in
   **bold** (it shows up as `XG_GPA100`). Click **Connect**.
6. When connected, the amp's **BT light stays on**. Change band on the radio
   and check that the band on the GPA100's display (lower-right corner) follows.

The app remembers the amp and reconnects to it at the next start.

### 4. Connect the ATU-100 tuner (optional)

The tuner needs the ESP32 module with its **Bluetooth** firmware.

1. Close the Bluetooth link of any other program or phone that uses the tuner.
   The tuner serves one connection and the newest one takes over, so two
   programs would keep taking it from each other.
2. Under **Tuner (ATU-100, Bluetooth)**, click **Scan**, then **Connect** next
   to `ATU-100` (your callsign follows the name if you set one).
3. The panel shows SWR, power, L and C. Change band on the radio and check that
   **Last frequency sent to tuner** follows.

The app remembers the tuner and reconnects to it at the next start. If a link
drops it goes back to the tuner within a few seconds; the amp's link is
separate and is not touched. **Disconnect** frees the tuner for another
program. The tuner never appears in the amp's list.

**Tune** only starts the tune: you key the radio for it, at low power and with
the amp not amplifying.

If the log says that the link keeps dropping, look at the antenna first: a
closed metal box around the ESP32 blocks Bluetooth.

### 5. Point your other apps at rigctld

In WSJT-X, VarAC, and similar apps, choose rig **Hamlib NET rigctl** with
server `127.0.0.1:4532`. Don't let them open the radio's COM port directly:
rigctld owns it.

### Keying the amp (PTT)

Use the GPA100's rear **KEY** jack: a low level (below 0.7 V) puts the amp in
transmit. Wire it to your radio's PTT/key output.

The app can also report the radio's TX state over Bluetooth (**Report PTT to
amp**). That state comes from polling rigctld, so it arrives up to one poll
interval *after* the radio keys up, and later still when rigctld is busy. The
amp's relays can then switch while RF is present. Leave that option off unless
you understand the risk.

#### Digital modes (VARA, FT8, ...)

**Use the hardwired PTT for digital modes.** VARA, WSJT-X and similar apps key
the radio many times a minute, and each transmission starts with RF almost at
once. Keying the amp over Bluetooth can't keep up:

- rigctld serves one request at a time on the radio's serial port. While
  WSJT-X or VarAC is also polling it, a reply can take a second or more, so the
  amp would hear about PTT late.
- Hamlib can answer from its cache, so a PTT change at the radio may not be
  seen until the cache expires, however short the poll interval.

With the **KEY** jack wired to the radio's PTT output, the amp switches with
the radio. Bluetooth then only has to carry band changes, which it does
reliably. Let VARA, VarAC or WSJT-X key the radio through rigctld (PTT method
**CAT**), as usual.

If you do use **Report PTT to amp**, keep the poll interval short (the minimum
is 50 ms) and add a TX delay in the digital app so audio starts after the amp
has switched. With that option on, the app reads PTT on every poll and the
frequency only every 500 ms, to keep the load on rigctld down.

Replies from rigctld that take a second or more are logged as
`rigctld slow: 'f' took 1.4 s`. The app waits up to 10 s for a reply before it
reconnects to rigctld.

### Radio doesn't answer (timeouts)

If the log shows `Communication timed out` and the status stays **not
connected**, while the model, port and baud are right, the cable is the usual
cause. Many radios and USB-serial cables (CH340, CP210x, PL2303 and some FTDI
leads) carry only TX, RX and ground, but some Hamlib rig profiles ask for
RTS/CTS hardware handshake. The Kenwood TS-590S profile, which the FX4CR and
other Kenwood-style radios use, is one of them.

Tick **USB-serial cable (no handshake)** in rigctld settings and click
**Apply & restart**. That adds this to rigctld's command line:

```
--set-conf=serial_handshake=None,rts_state=OFF,dtr_state=OFF
```

which turns the handshake off and holds RTS and DTR low (on some radios those
lines key the transmitter or reset the CAT port). **Test connection** tries
this for you when the first attempt fails. When the selected port is one of
those chips, the settings show a reminder.

If that doesn't help, check the baud rate in the radio's menu and that no
other program (WSJT-X, the radio maker's software) has the port open.

## Settings file

- Windows: `%APPDATA%\gpa100_server\config\config.toml`
- Linux: `~/.config/gpa100_server/config.toml`

Set the environment variable `GPA100_SERVER_CONFIG` to use a different file,
for example for a portable install.

## Windows troubleshooting

- **No window appears:** a copy may still be running in the background. End
  `gpa100_server.exe` (and `rigctld.exe`) in Task Manager, then start it again.
- **"GPA100 Server could not start":** the app tries DirectX 12/Vulkan first,
  then OpenGL. If both fail, update the graphics driver (on many laptops that
  means the Intel driver from the laptop maker or Intel, not "Microsoft Basic
  Display Adapter").
- **Log file:** every run writes `%APPDATA%\gpa100_server\config\gpa100_server.log`
  (the previous run's is `gpa100_server.old.log`). Send it along when you ask
  for help.
- **Window never appears (graphics hang):** on some PCs DirectX 12/Vulkan
  neither works nor fails. If no window shows within 20 seconds, the app
  restarts itself with OpenGL and remembers that choice (in the file
  `use-opengl` next to the log; delete it to try DirectX again).
- **Force a renderer:** set the environment variable `GPA100_RENDERER` to `glow`
  (OpenGL) or `wgpu` (DirectX 12/Vulkan).
- **"Windows protected your PC":** the setup isn't code-signed yet. Click
  **More info**, then **Run anyway**.
- **It only works as administrator:** an earlier admin run may have left a
  settings file your normal account can't use. Delete
  `%APPDATA%\gpa100_server`, then start the app normally.

## Building from source

Install Rust (<https://rustup.rs>), then:

```sh
cargo build --release
```

The Windows installer script is `installer/gpa100_server.iss` (Inno Setup);
the release workflow builds it, and the comment at its top shows how to build it by hand.

Linux needs the D-Bus development files: `sudo apt install libdbus-1-dev pkg-config`.

## How the Bluetooth link works

Xiegu has not published this protocol. The details below were learned from the
open-source [TCI-BLE-CI-V-Bridge](https://github.com/K7MDL2/TCI-BLE-CI-V-Bridge)
project. This program is an independent implementation and copies none of
that project's code.

- The GPA100 is a Bluetooth LE peripheral with a serial-style service, `0xFFE0`,
  and one characteristic, `0xFFE1`, for notify and write. The app connects to
  it as the central.
- The amp expects an Icom IC-705, so the app answers as one: CI-V radio address
  `0xA4`, controller address `0xE0`. Frames look like
  `FE FE <to> <from> <cmd> [data] FD`.
- **Handshake** (Icom Bluetooth pairing): the amp sends `FE F1 00 61 … FD` and
  `FE F1 00 62 … FD`, and the app echoes them. Then the amp sends
  `FE F1 00 63 … FD`, and the app replies `FE F1 00 63 01 FD` followed by
  `FE F1 00 64 FD`.
- **Polls from the amp:**

  | Amp sends              | App replies                                |
  |------------------------|--------------------------------------------|
  | `FE FE A4 E0 03 FD`    | `FE FE E0 A4 03 <5 BCD bytes> FD` (frequency) |
  | `FE FE A4 E0 1C 00 FD` | `FE FE E0 A4 1C 00 <00/01> FD` (TX state)  |
  | `FE FE A4 E0 19 00 FD` | `FE FE E0 A4 19 00 A4 FD` (radio ID)       |

- The app also sends a frequency frame on its own, on connect and on every
  change. For example, 14.074 MHz is `FE FE E0 A4 03 00 40 07 14 00 FD`.

Messages appear in the log pane at the bottom of the window. To also log every Bluetooth frame, start the app with the environment variable `RUST_LOG=gpa100_server=debug`.

## License

Copyright (C) 2026 WR9R

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version. See [LICENSE](LICENSE) for the full text.

This program is distributed WITHOUT ANY WARRANTY, without even the implied
warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.
