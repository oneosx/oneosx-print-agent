# Server mode

[English](server.md) | [简体中文](server.zh-CN.md)

`oneosx-print-server` is oneosx Print Agent without the desktop UI, suitable for running on a Raspberry Pi, NAS, or LAN server as a print server for the whole LAN. It uses the same core as the desktop app: the same job model, printers, HTTP API, and Bluetooth access; management is done in the browser and protected by an administrator password.

## Requirements

- Linux, x64 or ARM64, glibc 2.35 or later: Debian 12, Ubuntu 22.04 or later, 64-bit Raspberry Pi OS (Bookworm or later).
- System printers go through CUPS (`sudo apt install cups`). CUPS is not needed if you only use network printers (RAW, IPP).
- Printing HTML requires Chromium, Chrome, or Edge; see [HTML printing](#html-printing).
- Bluetooth access requires BlueZ; see [Bluetooth](#bluetooth).

## Installation

1. Download `oneosx-print-server-<version>-linux-x64.tar.gz` or `-linux-arm64.tar.gz` for your architecture from [Releases](https://github.com/oneosx/oneosx-print-agent/releases), and verify it with `SHA256SUMS` from the release page:

   ```bash
   sha256sum --ignore-missing -c SHA256SUMS
   tar xzf oneosx-print-server-*-linux-*.tar.gz
   ```

2. Create a dedicated account, and install the program and service:

   ```bash
   sudo useradd --system --no-create-home --shell /usr/sbin/nologin oneosx-print
   sudo install -m 0755 oneosx-print-server /usr/local/bin/
   sudo install -m 0644 oneosx-print-server.service /etc/systemd/system/
   sudo systemctl daemon-reload
   sudo systemctl enable --now oneosx-print-server
   ```

The service runs under the `oneosx-print` account, stores data in `/var/lib/oneosx-print-server`, and uses fixed port 19100. The service starts at boot and restarts automatically 5 seconds after an abnormal exit.

If you do not want to install it as a service, you can also run `./oneosx-print-server` directly: data is stored in `~/.config/oneosx-print-server`; if a `data/` directory exists next to the program, it is used instead (same as portable mode in the desktop app).

Command-line options:

| Option | Description |
| --- | --- |
| `--data-dir DIR` | Data directory |
| `--port N` | Listen on this port only. When omitted, use the first free port in 19100–19109 |
| `--tls-cert PEM --tls-key PEM` | Switch to HTTPS; see [HTTPS](#https) |
| `reset-password` | Clear the administrator password; see [Forgot password](#forgot-password) |

In server mode, LAN access is always on and cannot be turned off.

## First-time setup

On the first start there is no administrator password yet; the program prints an 8-digit setup code to the log, and it changes on every start:

```bash
journalctl -u oneosx-print-server | grep 'setup code'
```

From any computer on the LAN, open `http://<server address>:19100/` in a browser (it redirects to `/admin/`) and enter the setup code and a new administrator password (at least 8 characters). Once setup is complete, the setup code is invalidated and you log in with the password from then on.

- Login expires after 12 hours of inactivity.
- After 5 wrong passwords or setup codes from the same address within one minute, all further attempts are rejected for the next minute (`rate_limited`).
- You can change the administrator password in Settings; changing it logs out all other logged-in browsers.

## Admin UI

`/admin/` is the desktop app UI: printers, jobs, access, devices, logs, and settings are all managed here, with live updates. Differences from the desktop app:

- Desktop features such as start on boot and the tray are absent; the service is managed by systemd.
- LAN access cannot be turned off.
- The test label title is `oneosx` and does not change with the UI language.
- The template designer works, but web pages cannot request a design (`POST /api/v1/design` returns `design_unavailable`): on a server, no one is sitting in front of the designer waiting.
- Job content sent from the browser and exported templates are downloaded directly by the browser without a save dialog.

The mobile pairing page remains at `/m/`.

## Access methods

- **Phones and other devices**: Generate a pairing code under Devices in the admin UI; devices use the token obtained through pairing to access `http://<server address>:19100` (see [sdk.md](sdk.md)).
- **Web pages (JS SDK)**: Origin authorization only accepts requests initiated on the machine running the agent, so web pages on other computers also connect with a pairing token.
- **Bluetooth**: see below.
- **Cloud relay**: Enter the relay service address in Settings; internet business systems and phones send jobs through the relay, see [relay.md](relay.md).
- **Phone system printing**: Turn on "Share on the LAN" in the printer menu, and iPhone (AirPrint) and Android (Mopria) can find this printer directly. Requires mDNS (5353/UDP) to be reachable on the LAN.
- **Legacy software**: Add a "Virtual network printer", and legacy software sends raw commands to the server as "network printer IP + port". The port must not be the same as the service port; on Linux, ports below 1024 require extra privileges, so use a port above 1024 such as 9100.

## Printers

- **System printers**: The service lists print queues in local CUPS. Add printers with CUPS first (`http://localhost:631` or `lpadmin`); the agent discovers them automatically without a restart.
- **Network printers**: Add RAW (port 9100) or IPP printers in the admin UI; the printers do not need drivers installed in CUPS.
- **Printers on other computers**: Paste the pairing link from the agent on another computer (or another server) and select its printers. Jobs are forwarded to that agent to print.

## HTML printing

HTML jobs are converted to PDF with headless Chromium, Chrome, or Edge. On startup, the service looks in `PATH` for `chromium`, `chromium-browser`, `google-chrome-stable`, `google-chrome`, `microsoft-edge-stable`, and `microsoft-edge`; if several are found, it prefers the one not installed as a Snap package, and the log states which one it uses.

| System | Installation |
| --- | --- |
| Raspberry Pi OS, Debian | `sudo apt install chromium` |
| Ubuntu x64 | Google Chrome or Microsoft Edge `.deb` package |
| Ubuntu ARM64 | System-provided Snap Chromium; see limitations below |

Ubuntu's `chromium` (Snap package) only works when `oneosx-print-server` is run directly by a regular logged-in user: the Snap browser's profile directory must be under that user's `~/snap/chromium/common/`. When installed as a systemd service as described above, the service account has no home directory, so install a `.deb`-based browser instead (such as Google Chrome).

After installing the browser, restart the service: `sudo systemctl restart oneosx-print-server`.

When no browser is available, HTML jobs are rejected at submission with error code `html_unavailable`; PDF, images, labels, and raw commands are unaffected.

Each HTML job starts a separate browser process; the page is handed to it and the PDF retrieved through a pipe (DevTools protocol), with no temporary files; the browser uses a one-time profile directory that is deleted after the job ends. Pages can only use inline content and `data:` URLs, and requests initiated by the page are all blocked; all of the browser's network traffic is pointed at a nonexistent proxy, so domain resolution always fails and no network access occurs. Browser processes that time out are killed. When rendering fails, the job error includes only the `ERROR` lines from the browser log.

## Bluetooth

The server can act as a Bluetooth peripheral to receive jobs just like the desktop app (protocol in [bluetooth.md](bluetooth.md); for Linux details, see the Linux section there). Requirements:

- A Bluetooth adapter that supports Low Energy (BLE) peripheral mode.
- BlueZ 5.62 or later, with `bluetooth.service` running (`sudo apt install bluez`; included in Raspberry Pi OS). The agent uses BlueZ through the system D-Bus and needs no extra privileges.
- Most distributions allow any user to use BlueZ over D-Bus. If a D-Bus permission error appears in the log, add the service account to the `bluetooth` group, then restart the service:

  ```bash
  sudo usermod -aG bluetooth oneosx-print
  sudo systemctl restart oneosx-print-server
  ```

- Pairing: the server edition acts as the Bluetooth pairing agent itself, so no separate pairing program needs to be installed or run. After Bluetooth is turned on, the agent keeps the adapter pairable while advertising; when a phone sends its first request, the system completes pairing without a confirmation code (Just Works), and only devices currently connected to this adapter are accepted. When Bluetooth is turned off or the agent exits, the agent restores the adapter's original pairable setting. This step only establishes an encrypted link; the phone still needs to exchange a pairing code generated in the agent for a token before it can submit jobs.
- If another pairing agent (such as `bt-agent`) is already running on the system, the agent takes over as the default agent after startup, and the original agent takes effect again after the agent stops.

Then turn on Bluetooth access in Settings in the admin UI. If the status shows "Unavailable", the log has the specific reason.

On Linux, only one Bluetooth device is served at a time.

## HTTPS

HTTP is the default, and the administrator password and login credentials are transmitted in cleartext over the LAN. If the network is not trusted, enable HTTPS: prepare a PEM certificate chain (server certificate first) and private key that the service account can read:

```bash
sudo install -d -m 0750 -g oneosx-print /etc/oneosx-print-server
sudo install -m 0640 -g oneosx-print cert.pem key.pem /etc/oneosx-print-server/
sudo systemctl edit oneosx-print-server
```

Write the following in the editor that opens:

```ini
[Service]
ExecStart=
ExecStart=/usr/local/bin/oneosx-print-server --data-dir /var/lib/oneosx-print-server --port 19100 --tls-cert /etc/oneosx-print-server/cert.pem --tls-key /etc/oneosx-print-server/key.pem
```

Save, then run `sudo systemctl restart oneosx-print-server`. Once enabled, all endpoints (admin UI, print API, mobile page) use HTTPS only, and the login cookie carries the `Secure` flag. The certificate must be trusted by the browsers and devices that access it (import self-signed certificates first).

## Forgot password

```bash
sudo -u oneosx-print oneosx-print-server reset-password --data-dir /var/lib/oneosx-print-server
sudo systemctl restart oneosx-print-server
journalctl -u oneosx-print-server | grep 'setup code'
```

Run this as the service account (`sudo -u oneosx-print`); otherwise the password file becomes owned by root and the service cannot read it. After restarting, set a new password by following [First-time setup](#first-time-setup).

## Backup and migration

The data directory (default `/var/lib/oneosx-print-server`) holds all state:

| File | Contents |
| --- | --- |
| `config.json` | Settings, network printers, printer profiles, authorized origins, and devices |
| `server.json` | Argon2id hash of the administrator password (readable only by the service account) |
| `logs/` | Daily rotating logs, kept for 7 days |

```bash
sudo systemctl stop oneosx-print-server
sudo tar czf oneosx-print-server-backup.tar.gz -C /var/lib oneosx-print-server
sudo systemctl start oneosx-print-server
```

To restore, stop the service, extract the directory back to its original location (keeping it owned by `oneosx-print` with permissions 0700), then start the service.

## Upgrade and uninstall

Upgrade: stop the service, overwrite `/usr/local/bin/oneosx-print-server` with the new version, then start it. The data directory does not need to change.

Uninstall:

```bash
sudo systemctl disable --now oneosx-print-server
sudo rm /etc/systemd/system/oneosx-print-server.service /usr/local/bin/oneosx-print-server
sudo rm -r /var/lib/oneosx-print-server   # also deletes the configuration and password
sudo userdel oneosx-print
```
