# eLeMeNt Loader

Portable loader for Alchitry and 8BC FPGA boards (Au, Au+, Au V2, Pt V2, MB03+ Ultimate, RetroCoreX):
program RAM, program / erase / verify SPI flash and a serial monitor, as a single executable (GUI + CLI).

**Status:** early development – Windows x64 test builds (GUI, RAM and flash programming, verify, erase). See [docs/SPEC.md](docs/SPEC.md).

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

## Building

See [docs/BUILD.md](docs/BUILD.md).

## Licence

GPL-3.0-only with an additional permission for linking with FTDI D2XX – see [LICENSE](LICENSE) and
[NOTICE.md](NOTICE.md).
