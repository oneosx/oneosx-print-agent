# BLE GATT Printers

[English](ble-printer.md) | [简体中文](ble-printer.zh-CN.md)

The agent can connect to a BLE GATT printer the same way it connects to a network printer. The current scope is intentionally limited to the **BLE GATT central role**: the agent discovers the device, connects, and writes print command bytes to a writable characteristic selected by the user. Bluetooth Classic (SPP / RFCOMM) printers are not supported.

## Supported scope

Suitable printers:

- Support BLE and expose a writable GATT characteristic for receiving print commands.
- Accept a raw byte command stream, such as TSPL, ZPL, ESC/POS, or CPCL, the same content a RAW TCP printer receives.
- Need no additional vendor handshake, authentication, or response acknowledgment for the command stream.

Not supported:

- Printers that only provide Bluetooth Classic SPP.
- BLE printers that require a proprietary vendor protocol, an encrypted handshake, or chunking/acknowledgment for specific packets.
- Transferring large documents over BLE; transfer speed depends on the device and connection interval, so it is suitable for labels and receipts.

The agent does not scan advertisements and connect automatically. It scans only once when you click “Discover BLE devices” in “Printers → Add printer → Bluetooth printer” (default 4 seconds, range 1–15 seconds).

## Adding a printer

1. Open “Printers → Add printer” and switch to “Bluetooth printer”.
2. Click “Discover BLE devices” and select a device from the list. The agent connects to the device and reads its GATT services.
3. Select a GATT service and writable characteristic. Only characteristics with the `write` or `write-without-response` property appear in the list.
4. Enter a name and choose the command language, resolution, text encoding, and paper for the printer model.
5. On save, the agent connects to the device again, confirms that the selected service and characteristic exist and are writable, and only then writes the printer to the configuration.

The configuration is stored in the `bluetoothPrinters` field of `config.json` in the data directory; the device identifier is a platform-dependent string and is not exposed in the HTTP printer list. Removing the printer clears related settings such as the default printer.

## Print flow

Bluetooth printers and RAW TCP printers share the same processing flow:

- Raw commands (`raw`) are written to the selected characteristic as-is, without re-encoding or changing line endings.
- Text (`text`) is converted using the encoding in the printer profile.
- Label templates and documents such as PDF, images, and HTML are laid out and encoded into command-language bytes according to the printer profile, then written.
- Each Bluetooth printer has its own serial queue; jobs can be canceled and are idempotent.
- Once the print commands have been written, the job becomes `submitted`. The Bluetooth channel cannot obtain the printer's paper-output confirmation, so the job does not automatically become `printed`.

When writing, the agent splits the data into chunks according to the ATT MTU (each chunk is MTU − 3 bytes): macOS and Windows read the negotiated MTU, while Linux uses the default value of 23 (20 bytes of data). If the characteristic supports both write modes, `write-without-response` is preferred; otherwise `write` is used.

## System requirements

- **macOS**: Allow the agent to use Bluetooth in the system prompt; the app bundle already includes the Bluetooth usage description.
- **Windows**: Windows 10 or later; the adapter must support the BLE central role (most modern adapters do).
- **Linux**: BlueZ 5.62 or later, the `bluetooth` service running, and the user running the agent must have permission to access BlueZ over D-Bus. The adapter must support the BLE central role.

## Errors and troubleshooting

- `bluetooth_unavailable`: No Bluetooth adapter, Bluetooth is turned off, or the system has not granted Bluetooth permission.
- `connect_failed` / `connect_timeout`: The device cannot be found or connected to. Check that the printer is on, in range, and not occupied by a phone or another host.
- `write_failed`: The connection was established, but the selected service/characteristic cannot be found, the characteristic is not writable, or the GATT write failed. Run discovery again and check whether the UUID changed.
- Failed jobs can be retried; event push and the job page display standardized error messages.

## Not yet verified

The M7 implementation is verified by cross-platform compilation and simulated tests, and has not yet been accepted on a real BLE printer. Actual models, firmware, MTU, and firmware acceptance of chunked writes may vary; when verifying, record the printer model, OS version, connected characteristic UUID, and result.
