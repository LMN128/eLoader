# eLeMeNt Loader

Loader for eLeMeNt and Alchitry boards (Au, Au+, Au V2, Pt V2, MB03+ Ultimate, RetroCoreX):
program RAM, program / erase / verify SPI flash and a serial monitor, as a single executable (GUI + CLI).

**Status:** early development – Windows x64, Linux x64 / ARM64 and macOS (universal) builds. See [docs/SPEC.md](docs/SPEC.md).

## Usage (current test build)

Start `eloader.exe` without arguments for the GUI. Command line:

```
eloader list          # list connected boards
eloader info          # board details + FPGA IDCODE over JTAG
eloader info -d 1     # second board
eloader ram design.bit   # program the FPGA RAM (.bit or .bin), 30 MHz JTAG by default
eloader flash design.bit # program the configuration flash (+ verify, reboot from flash)
eloader verify design.bit
eloader erase            # erase the whole flash
eloader read dump.bin    # read the flash into a file
eloader --help
```

Each board is shown as manufacturer / product description / serial number, as stored in the FTDI EEPROM.

Windows: keep `ftd2xx.dll` next to `eloader.exe`. Settings and file slots are saved in
`eloader-settings.json` in the same folder. The executable is not signed yet; if SmartScreen
appears, choose *More info → Run anyway*.

## Download

Ready-to-run packages for all platforms are on the [Releases](https://github.com/LMN128/eLoader/releases) page.

## Platforms

| Platform | Package | USB access |
|---|---|---|
| Windows x64 | `eloader.exe` + `ftd2xx.dll` | FTDI D2XX (installed by Windows with the FTDI driver) |
| Linux x64 / ARM64 *(experimental)* | `eloader` (glibc 2.28+) | direct USB, needs the udev rule once |
| macOS 11+ (Intel + Apple Silicon) *(experimental)* | `eLeMeNt Loader.app` + `eloader` CLI | direct USB |

The USB access method can be changed with `--backend d2xx|usb` (or `ELOADER_BACKEND`).

If flash programming fails with USB errors (`FT_IO_ERROR`), lower the JTAG clock: in the GUI under
**Settings → Flash JTAG speed**, on the command line with `--speed 15` (MHz, default 30).

**Linux** – allow access to the boards once (then replug the board):

```
eloader udev | sudo tee /etc/udev/rules.d/99-eloader.rules
sudo udevadm control --reload-rules && sudo udevadm trigger
```

Only the JTAG channel is detached from the `ftdi_sio` driver; the UART channel stays a serial port.

**macOS** – the app is not notarized: right-click → *Open* the first time, or run
`xattr -dr com.apple.quarantine "eLeMeNt Loader.app"`.

## Building

See [docs/BUILD.md](docs/BUILD.md).

## Licence

GPL-3.0-only with an additional permission for linking with FTDI D2XX – see [LICENSE](LICENSE) and
[NOTICE.md](NOTICE.md).
