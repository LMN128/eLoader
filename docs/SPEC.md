# eLeMeNt Loader – Specification v1

Status: **draft for review** · 2026-12-01 · Repository: https://github.com/LMN128/eLoader

## 1. Goal

A portable, cross-platform application (GUI + CLI) for loading bitstreams into eLeMeNt and Alchitry boards
over FTDI JTAG: program RAM, program SPI flash, erase and verify flash, plus a serial monitor. It builds on
Alchitry Loader / Alchitry Labs V2 but is an independent rewrite in Rust.

## 2. Scope of v1

### 2.1 Supported boards

| Board | FPGA | IDCODE | FTDI product description | Flash | Bridge |
|---|---|---|---|---|---|
| Alchitry Au | xc7a35t-1 ftg256 | 0362D093 | `Alchitry Au` | verify | `a35t_256` |
| Alchitry Au+ | xc7a100t-1 ftg256 | 13631093 | `Alchitry Au+` | verify | `a100t_256` |
| Alchitry Au V2 35T | xc7a35t-2 ftg256 | 0362D093 | `Alchitry Au V2` | verify (Flash ID) | `a35t_256` |
| Alchitry Au V2 50T | xc7a50t-2 ftg256 | 0362C093 | `Alchitry Au V2 50T` | verify | `a50t_256` |
| Alchitry Pt V2 100T | xc7a100t-2 fgg484 | 13631093 | `Alchitry Pt V2` | verify | `a100t_484` (shared with RetroCoreX) |
| Alchitry Pt V2 200T | xc7a200t-2 fbg484 | 13636093 | `Alchitry Pt V2 200T` | verify | `a200t_484` |
| MB03+ Ultimate | xc7s50-1 fgga484 | 0362F093 | `MB03+ Ultimate` | SST26 | `s50_484` |
| RetroCoreX | xc7a100t-1 fgg484 | 13631093 | `RCX` (manufacturer `LMN128`) | same as Pt V2 | `a100t_484` (shared with Pt V2) |

- The IDCODE is compared using the mask `0FFFFFFF` (the upper 4 bits are the silicon revision).
- Serial numbers are not unique across boards (Pt V2 and RetroCoreX both use `000014`): boards are identified by
  serial number + description, and channels are opened by USB location.
- Boards sharing an IDCODE (Au / Au V2 35T; Au+ / Pt V2 100T / RetroCoreX) are told apart by the FTDI description only.
- Interface A of the FT2232H is JTAG (MPSSE), interface B is the UART.
- The board list is **data driven** (a table in code, later also an external `boards.toml`), so eLeMeNt HW can be
  added without changing the logic.
- Bridges depend only on the FPGA part and package (the flash uses the dedicated configuration pins), so boards
  with the same FPGA share one bridge. All bridges are built for speed grade **-1**, which also runs on -2 parts.
- Out of scope for v1: Alchitry Cu (iCE40), eLeMeNt HW (added once known).

### 2.2 Board identification

1. **USB enumeration**: VID/PID (FT2232H `0403:6010`) and the product description from the FTDI EEPROM → board
   type from the table. D2XX appends the channel letter to the description (` A` / ` B`) and to the serial number
   (`A` / `B`); USB (nusb) does not – comparison is done without the suffix.
2. **JTAG IDCODE**: checked **before every operation** (RAM, Flash, Verify, Erase, Read) with mask `0FFFFFFF`.
   On mismatch the operation fails (exit code 3).
3. **Flash JEDEC ID** after the bridge is loaded → flash type and size.
4. **`.bit` header**: contains the target part (e.g. `7a100tfgg484`) → compared with the board (also catches a
   package mismatch, which the IDCODE cannot detect). A mismatch is an error, can be overridden with `--force`.
- Unknown board (blank / foreign EEPROM): shown as *Unknown board* with the FPGA detected from the IDCODE; only RAM
  loading is allowed. `--board <type>` forces a board type (the IDCODE is still checked).

### 2.3 Board display

Each detected board is shown (GUI and CLI `list`) as:

```
<Manufacturer>
    <Product description>
        <Serial number>
```

e.g.

```
LMN128
    MB03+ Ultimate
        LMN128-050
```

The values come from the FTDI EEPROM (Manufacturer, Description, SerialNumber), without the D2XX channel suffix.
Below that the detected board type and, after the first JTAG access, the FPGA (IDCODE) are shown.

### 2.4 Features

| Feature | GUI | CLI | Notes |
|---|---|---|---|
| Detect connected boards (manufacturer, description, serial number, index) | ✔ | ✔ | Auto refresh on plug / unplug |
| Program RAM (volatile) | ✔ | ✔ | JTAG CFG_IN per UG470 |
| Program Flash (persistent) | ✔ | ✔ | Through the bridge; only the required range is erased (4 KB sectors) |
| Erase Flash | ✔ | ✔ | Whole flash |
| Verify Flash | ✔ | ✔ | Read back and compare; optionally automatic after programming (default: on) |
| Read Flash to file | – | ✔ | Backup / diagnostics |
| Info (IDCODE, flash JEDEC ID, bridge version) | ✔ | ✔ | |
| Serial monitor | ✔ | ✔ | Interface B, selectable baud rate, text / hex, save log |
| Input formats `.bit` and `.bin` | ✔ | ✔ | For all operations (RAM, Flash, Verify). For `.bit` the header (design, part, date) is parsed and shown and the payload is extracted; `.bin` is used as is |
| Log + progress | ✔ | ✔ | CLI: progress bar, `--json` for machine-readable output |
| File slots (up to 8) | ✔ | ✔ | See 4.3 |

## 3. Architecture

Rust workspace, edition 2024, a single binary `eloader` (no arguments → GUI, with arguments → CLI).

```
eLoader/
├─ crates/
│  ├─ eloader-ftdi/     # FTDI access + MPSSE; backends: D2XX (loaded at runtime), nusb (direct USB)
│  ├─ eloader-jtag/     # TAP state machine, shift IR/DR, clock frequency
│  ├─ eloader-core/     # boards, Xilinx 7-series configuration, bridge protocol, flash, verify, .bit parser
│  └─ eloader-serial/   # serial monitor (serialport crate)
├─ app/                 # eloader binary: CLI (clap) + GUI (eframe/egui)
├─ bridge/              # bridge bitstream sources (Verilog, XDC, Tcl); bin/ with prebuilt bitstreams
├─ dist/                # udev rule, icons, Info.plist, packaging scripts
├─ third_party/         # redistributable FTDI D2XX binaries + licence
├─ docs/                # SPEC.md, BRIDGE.md, BUILD.md
└─ .github/workflows/   # CI: tests + release builds
```

### 3.1 Layers

1. **Transport (`eloader-ftdi`)** – trait `FtdiPort` (write, read, purge, set_bitmode, latency, …).
   - `D2xxPort`: `ftd2xx.dll` / `libftd2xx` loaded at runtime (`libloading`); default on Windows.
   - `UsbPort`: direct access via `nusb` (pure Rust, no libusb); default on Linux and macOS.
   - `--backend d2xx|usb`, automatic fallback.
   - On top of that `Mpsse` (clock divider, TCK/TDI/TMS commands, buffering).
2. **JTAG (`eloader-jtag`)** – TAP states, `shift_ir`, `shift_dr` (with progress callback), checked shifts.
   Testable against a mock transport.
3. **Core (`eloader-core`)**
   - `Board` (table data), board detection.
   - `Xilinx7`: `program_ram(bitstream)` = JPROGRAM → ISC_NOOP (wait for INIT) → CFG_IN → JSTART, status check (DONE).
   - `Bridge`: loads the bridge bitstream (embedded in the binary, `include_bytes!`) and speaks the protocol in ch. 5.
   - `Flash`: JEDEC ID → flash table (size, sector, quirks such as SST26 global unlock `ULBPR 0x98`).
   - Operations are blocking, with a progress callback and cancellation (cancel token); the GUI runs them in a
     background thread.
4. **App** – CLI and GUI on top of the same core API, shared logger.

### 3.2 Dependencies (proposed)

`eframe`/`egui`, `rfd` (file dialogs), `clap`, `indicatif`, `nusb`, `libloading`, `serialport`,
`thiserror`/`anyhow`, `tracing`, `serde`/`toml`. All MIT/Apache-2.0 → compatible with GPL-3.0.

## 4. User interface

**Language: English only** (GUI, CLI output and error messages), no localization.

### 4.1 CLI

```
eloader                         # starts the GUI
eloader list [--json]           # list boards: index, manufacturer, description, serial, board type
eloader info                    # IDCODE, flash ID, flash size, bridge version
eloader ram    <file.bin|.bit> | --slot <n>
eloader flash  <file.bin|.bit> | --slot <n> [--no-verify]
eloader verify <file.bin|.bit> | --slot <n>
eloader erase
eloader read   <out.bin> [--size <bytes>]
eloader nor read <out.bin>      # RetroCoreX parallel flash (FLASH1)
eloader nor write <in.bin> [--no-verify]
eloader serial [--baud 115200] [--hex] [--log <file>]
eloader slots  [set <n> <path> [--name <text>] | clear <n>]
eloader udev   install|print    # Linux only

Common options:
  -b, --board <type>        force board type (otherwise auto-detect)
  -d, --device <index|SN>   select a board when several are connected (default 0)
      --backend <d2xx|usb>
      --freq <Hz>           JTAG clock (default depends on the operation)
      --speed <MHz>         max JTAG clock for flash commands, 1-30 (default 30; GUI: Settings)
      --json                machine-readable output
      --force               ignore a part mismatch in the .bit header (the IDCODE is always checked)
  -v, --verbose / -q, --quiet
```

Exit codes: 0 OK, 1 general error, 2 board not found, 3 IDCODE / board type mismatch, 4 verify failed, 5 cancelled.

### 4.2 GUI (egui)

- **Main window**: board list (auto refresh, display per 2.3), file slots (4.3), buttons *Program RAM*,
  *Program Flash*, *Verify*, *Erase*, checkbox *Verify after programming*, progress bar, *Cancel* button, log panel.
- **Serial monitor tab**: port of the selected board, baud rate, text/hex, send line, clear, save.
- **Settings**: light/dark theme, UI scale, default backend. Stored together with the slots in
  `eloader-settings.json` next to the executable (portable – the settings travel with the program folder).
- **About**: version, GPL-3.0 licence, credits to Alchitry (MIT/GPL code), link to the source code.
- If USB access is missing (Linux), a dialog offers to install the udev rule.

### 4.3 File slots

- Up to **8 slots**, each = path to a `.bit`/`.bin` + optional short name (e.g. "Core 1.4 release").
- In the GUI a list of 8 rows with a radio button: one click selects the slot used by *Program RAM / Flash / Verify*.
  Each slot has a browse button (drag & drop onto the row works too) and a clear button.
- Each slot shows: file name, size, modification date, for `.bit` the part and design from the header; a warning if
  the file does not exist or its part does not match the selected board.
- Slots (path + name) and the selected slot are stored in the settings immediately and restored on start.
- The file is re-read every time an operation starts (picks up a fresh Vivado build without re-selecting it).
- CLI: `eloader flash --slot <1-8>` (same for `ram`, `verify`); `eloader slots` lists the slots,
  `eloader slots set <n> <path> [--name <text>]`, `eloader slots clear <n>`.

## 5. Bridge bitstream

Own bridge (Vivado 2026.1), a new design replacing `au-bridge` / `mb-bridge`. Full description in
[`docs/BRIDGE.md`](BRIDGE.md).

- One RTL file (`bridge/rtl/eloader_bridge.v`) for all FPGAs; `bridge/build.tcl` builds every variant in
  batch mode and looks up the dedicated flash pins from the package. Only `bridge/bin/*.bin` is tracked.
- **Protocol v1**: `USER1` = SPI pass-through (one DR scan = one SPI transaction, `TCK` = SPI clock),
  `USER2` = 32-bit ID `"ELB"` + protocol version.
- No user clock, no IP cores, no board-specific pins; all flash-type logic (JEDEC ID, unlock, erase, program,
  read) lives in the application.
- The loader checks the bridge ID and protocol version after loading it.

## 6. Distribution

- Windows x64 (D2XX), Linux x64 / ARM64 and macOS universal (direct USB via `nusb`); built by GitHub Actions.
- Portable files, no installer, published as GitHub Releases:
  - `eloader-<ver>-windows-x64.zip` (`eloader.exe` + `ftd2xx.dll`), later `…-windows-arm64.zip`
  - `eloader-<ver>-linux-x64`, `…-linux-arm64` (static binary, possibly AppImage)
  - `eloader-<ver>-macos-universal.zip` (`eLeMeNt Loader.app`)
- Bridge bitstreams are embedded in the binary.
- Windows: the FTDI D2XX DLL is shipped next to the exe (FTDI redistributable licence); the system copy is used as a
  fallback. Without D2XX, fallback to the USB backend (requires WinUSB).
- Linux: `dist/99-eloader.rules` (FTDI access for group `plugdev` / uaccess).
- Unsigned for now – the README explains how to get past SmartScreen / Gatekeeper.
- The application version is the content of `VERSION` (shown in the GUI and by `eloader --version`).
- Windows builds are cross-compiled (`x86_64-pc-windows-gnu`, MinGW); see `docs/BUILD.md`.

## 7. Quality

- Unit tests: MPSSE commands, JTAG shifts, `.bit` parser, bridge protocol – against a mock transport.
- Hardware test matrix (manual, checklist in `docs/TESTING.md`): each board × RAM / Flash / Verify / Erase × platform.
  Boards available for testing: Au, Au+, Pt V2, RetroCoreX, MB03+ Ultimate.
- CI (GitHub Actions): `cargo fmt`, `clippy`, tests, release builds for all targets.
- Every source file carries `SPDX-License-Identifier: GPL-3.0-only`; derived code keeps its original copyright.
- Everything in the repository (code, comments, documentation, commit messages) is in English.

## 8. Risks

| Risk | Impact | Mitigation |
|---|---|---|
| macOS: the system FTDI driver (AppleUSBFTDI / DEXT) may block direct access to interface A | USB backend does not work on macOS | Prototype early; D2XX as fallback on macOS |
| Linux: `ftdi_sio` holds interface A | Driver must be detached | `nusb` detaches interface A only, UART on B stays |
| Unknown flash types on Au V2 / Pt V2 | Bridge / flash table | Read JEDEC ID, flash table in the application |
| Large bitstreams (200T ≈ 9.7 MB) | Programming time | Tune JTAG clock and block size, measure |
| Unsigned binaries | OS warnings | Instructions; signing later |
| The D2XX linking exception can only be granted for our own code, not for code taken from Alchitry V2 (GPL-3.0-only) | Licence ambiguity for the D2XX backend | Derive FTDI/JTAG parts from MIT sources (Alchitry-Loader) and own work; take from V2 only logic independent of D2XX; or ask Alchitry for permission |

## 9. Phases (Windows x64 first)

1. **A – Skeleton**: workspace, `eloader list` (D2XX, display per 2.3), `eloader info` (IDCODE).
2. **B – RAM**: `eloader ram` with `.bit` and `.bin` for all boards.
3. **C – GUI**: main window, board list, slots, Program RAM, log, progress.
4. **D – Bridge v2**: Vivado projects + Tcl build for all FPGAs, `flash`, `erase`, `verify`, `read`.
5. **E – Serial monitor** (CLI + GUI).
6. **F – Release**: Windows package, README; then Linux / macOS / ARM64.
7. Later: eLeMeNt HW.

## 10. Open questions

- Exact FTDI descriptions and flash types of the Alchitry boards (read with `eloader list` / `info`).
- Reference: *openFPGALoader* (spiOverJtag bridges for many FPGAs) – check licence and usefulness.

---

Licence: GPL-3.0-only (because of code derived from Alchitry Labs V2, which is GPL-3.0-only) with an additional
permission for linking with FTDI D2XX. Parts derived from Alchitry Loader / au-bridge (MIT, © 2019 Alchitry) and
Alchitry Labs V2 / Alchitry-Interface (GPL-3.0, © Alchitry).
