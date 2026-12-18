# Flash bridge

To program the configuration SPI flash, eLeMeNt Loader first loads a small *bridge* design into the FPGA
over JTAG. The bridge connects the JTAG user scan chains to the flash. Afterwards the loader reboots the
FPGA (JPROGRAM) so it configures itself from the new flash content.

## Design

Source: `bridge/rtl/eloader_bridge.v` (one file for all FPGAs).

| Scan chain | IR | Function |
|---|---|---|
| USER1 (`BSCANE2` chain 1) | `0x02` | SPI pass-through: during Shift-DR the flash `CS#` is low, `TCK` drives the flash clock (`CCLK` via `STARTUPE2.USRCCLKO`), `TDI` → `MOSI`, `MISO` → `TDO`. **One DR scan = one SPI transaction.** |
| USER2 (`BSCANE2` chain 2) | `0x03` | 32-bit ID register, captured in Capture-DR: `0x454C42vv` = `"ELB"` + protocol version `vv` (currently `01`). |

- No user clock, no clocking wizard, no FIFO IP: the whole design runs from `TCK`.
- No board-specific pins: the flash always sits on the dedicated configuration pins (`FCS_B`, `D00_MOSI`,
  `D01_DIN`, `D02`, `D03`, `CCLK`). `build.tcl` looks them up from the package (`PIN_FUNC`), so a bridge
  depends only on the FPGA part and package.
- `D02` / `D03` (`WP#` / `HOLD#`) are driven high; the flash is used in single-bit SPI mode.
- All flash knowledge (commands, unlocking, sizes) lives in the application, so new flash types need no new
  bitstream.
- Optional running light (`ELOADER_LEDS`, board specific variants only): eight active-high user LEDs show a
  "Knight Rider" light with a dimmed tail while the bridge is loaded, i.e. during flash programming, verify
  and erase. It runs from the internal configuration oscillator (`STARTUPE2.CFGMCLK`, about 65 MHz, so about
  8 steps per second). The LED pins are listed per variant in `build.tcl` (`VARIANT_PINS`).
- Optional parallel NOR flash (`ELOADER_NOR`, RetroCoreX `FLASH1`, SST39VF160x/320x x16): USER3 (IR `0x22`)
  is a 48-bit command register. Shifted in: `[3:0]` op (0 NOP, 1 SET_ADDR, 2 READ at the address counter
  then +1, 3 WRITE one bus cycle, 4 PROGRAM = `555/AA`, `2AA/55`, `555/A0`, data at the address counter
  then +1), `[27:4]` word address, `[43:28]` data. The operation starts in Update-DR and runs on `TCK`, so
  the loader clocks TCK in Run-Test/Idle afterwards (read and write 7 clocks, program 28 clocks, plus the
  10 µs word program time). Captured: `[15:0]` last read word, `[16]` RY/BY#, `[17]` busy, `[47:32]`
  `0x4E52` ("NR"). The SRAM on the same bus (`RAM1`) is held deselected, `WP#` is driven high, `RY/BY#`
  has the FPGA pull-up. The loader reads many words per USB round trip (queued DR scans), erases 2 KWord
  sectors (or the whole chip for large files, toggle-bit polling) and maps files in little-endian word
  order (byte `2n` = DQ7..0 of word `n`).

This replaces the FIFO-based protocol of Alchitry's `au-bridge` (and the LMN128 `mb-bridge`), whose
streaming write is faster but tied to one flash type and to a board clock.

## Variants

| Variant | Part | Boards |
|---|---|---|
| `a35t_256` | xc7a35tftg256-1 | Alchitry Au, Au V2 35T |
| `a50t_256` | xc7a50tftg256-1 | Alchitry Au V2 50T |
| `a100t_256` | xc7a100tftg256-1 | Alchitry Au+ |
| `a100t_484` | xc7a100tfgg484-1 | Alchitry Pt V2 100T |
| `a200t_484` | xc7a200tfbg484-1 | Alchitry Pt V2 200T |
| `s50_484` | xc7s50fgga484-1 | MB03+ Ultimate |
| `rcx` | xc7a100tfgg484-1 | RetroCoreX: running light on LED0–LED7, parallel flash FLASH1 on USER3 |

Speed grade -1 bitstreams also run on -2 parts. Bank 14 is assumed to be 3.3 V (`LVCMOS33`) on all boards.

## Building (Vivado 2026.1 or newer)

Windows: run `bridge\build_all.bat` from a shell where `vivado` is on the PATH (e.g. after
`settings64.bat`). Or directly:

```
vivado -mode batch -source bridge/build.tcl -tclargs all            # all variants
vivado -mode batch -source bridge/build.tcl -tclargs s50_484        # one variant
vivado -mode batch -source bridge/build.tcl -tclargs rcx            # RetroCoreX
vivado -mode batch -source bridge/build.tcl -tclargs all project    # + .xpr projects for the GUI
```

Every `bridge/bin/<variant>.bin` is embedded at build time (`crates/eloader-core/build.rs`). Until
`rcx.bin` exists, RetroCoreX falls back to `a100t_484` (configuration flash only).

Results: `bridge/bin/<variant>.bin` (commit these) and `bridge/build/<variant>/` with reports, the generated
XDC, the `.bit` and the optional project (not tracked).

## Loader procedure (phase D)

1. Check the IDCODE, load `bridge/bin/<variant>.bin` into RAM (JTAG CFG_IN), wait for DONE.
2. Read USER2 and check `"ELB"` + protocol version.
3. Warm-up: one dummy USER1 transaction (`0xFF`), because `STARTUPE2` swallows the first 3 clock edges.
4. Read the JEDEC ID (`0x9F`). The `MISO → TDO` path delays read data by one bit relative to the shifted
   bits; the loader shifts one extra bit and calibrates the offset (0–2 bits) on the JEDEC ID
   (valid manufacturer byte, not `00` / `FF`).
5. Flash type from the JEDEC ID → size, sector size, quirks (e.g. SST26: global block-protection unlock
   `ULBPR 0x98` after `WREN`).
6. Erase the required 4 KB sectors (`0x20`, or `0xC7` for a full erase), page program 256 bytes (`0x02`),
   poll the status register (`0x05`, WIP bit) – each as a separate USER1 transaction.
7. Verify: read back (`0x03`) and compare.
8. JPROGRAM → the FPGA boots from the flash.

Bytes are sent MSB first on SPI, while JTAG shifts LSB first: the loader bit-reverses every byte.
