# eLeMeNt Loader – specifikace v1

Stav: **návrh k připomínkám** · 1. 12. 2026 · Repo: https://github.com/LMN128/eLoader

## 1. Cíl

Přenosná multiplatformní aplikace (GUI + CLI) pro nahrávání bitstreamů do FPGA desek Alchitry a 8BC
přes FTDI JTAG: do RAM, do SPI flash, mazání a ověření flash a sériový monitor. Navazuje na
Alchitry Loader / Alchitry Labs V2, ale jde o samostatný přepis v Rustu.

## 2. Rozsah v1

### 2.1 Podporované desky

| Deska | FPGA | IDCODE | FTDI popis (interface A) | Flash | Bridge |
|---|---|---|---|---|---|
| Alchitry Au | xc7a35t-1 ftg256 | 0362D093 | `Alchitry Au A` *(ověřit)* | ověřit | `au` |
| Alchitry Au+ | xc7a100t-1 ftg256 | 13631093 | `Alchitry Au+ A` *(ověřit)* | ověřit | `au_plus` |
| Alchitry Au V2 35T | xc7a35t-2 ftg256 | 0362D093 | `Alchitry Au V2` | ověřit (Flash ID) | `a35t` |
| Alchitry Au V2 50T | xc7a50t-2 ftg256 | 0362C093 | `Alchitry Au V2 50T` | ověřit | `a50t` |
| Alchitry Pt V2 100T | xc7a100t-2 fgg484 | 13631093 | `Alchitry Pt V2` | ověřit | `a100t_484` (sdílený s RetroCoreX) |
| Alchitry Pt V2 200T | xc7a200t-2 fbg484 | 13636093 | `Alchitry Pt V2 200T` | ověřit | `a200t_484` |
| 8BC MB03+ Ultimate | xc7s50-1 fgga484 | 0362F093 *(ověřit na HW)* | `MB03+ Ultimate A` | SST26 | `mb03u` |
| 8BC RetroCoreX | xc7a100t-1 fgg484 | 13631093 | *(doplnit – vlastní popis v EEPROM)* | stejná jako Pt V2 | `a100t_484` (sdílený s Pt V2) |

- IDCODE se porovnává s maskou `0FFFFFFF` (horní 4 bity = revize křemíku).
- Shodné IDCODE (Au / Au V2 35T; Au+ / Pt V2 100T / RetroCoreX) se rozliší jen podle FTDI popisu.
- Na interface A je JTAG (MPSSE), na interface B UART.
- Seznam desek je **datový** (tabulka v kódu, později i externí soubor `boards.toml`), aby šlo
  přidat eLeMeNt HW bez zásahu do logiky.
- RetroCoreX má flash zapojenou stejně jako Pt V2 100T → společný bridge `a100t_484`, syntetizovaný pro speed grade **-1**
  (nejpomalejší), takže běží na -1 i -2.
- Mimo rozsah v1: Alchitry Cu (iCE40), eLeMeNt HW (doplní se, až bude známé).

### 2.2 Identifikace desky

1. **USB výčet**: VID/PID (FT2232H `0403:6010`) a popis produktu z EEPROM FTDI → typ desky z tabulky.
   D2XX přidává k popisu písmeno kanálu (` A` / ` B`), libusb/nusb ne – porovnává se bez přípony.
2. **JTAG IDCODE**: ověřuje se **před každou operací** (RAM, Flash, Verify, Erase, Read) s maskou `0FFFFFFF`.
   Při nesouladu operace skončí chybou (návratový kód 3).
3. **Flash JEDEC ID** po nahrání bridge → typ a velikost flash.
4. **Hlavička `.bit`**: obsahuje cílový part (např. `7a100tfgg484`) → porovnání s deskou (zachytí i rozdíl pouzdra,
   který IDCODE nepozná). Při nesouladu chyba, potlačitelné volbou `--force`.
- Neznámá deska (prázdná / cizí EEPROM): zobrazí se jako *Unknown board* s FPGA zjištěným z IDCODE; povolen jen RAM load.
  Volbou `--board <typ>` lze typ vynutit (IDCODE se i tak ověří).

### 2.3 Funkce

| Funkce | GUI | CLI | Pozn. |
|---|---|---|---|
| Detekce připojených desek (typ, sériové číslo, index) | ✔ | ✔ | Automatické obnovení při připojení / odpojení |
| Program RAM (dočasně) | ✔ | ✔ | JTAG CFG_IN dle UG470 |
| Program Flash (trvale) | ✔ | ✔ | Přes bridge; maže se jen potřebný rozsah (4K sektory) |
| Erase Flash | ✔ | ✔ | Celá flash |
| Verify Flash | ✔ | ✔ | Zpětné čtení a porovnání; volitelně automaticky po zápisu (výchozí: zapnuto) |
| Read Flash do souboru | – | ✔ | Záloha / diagnostika |
| Info (IDCODE, Flash JEDEC ID, verze bridge) | ✔ | ✔ | |
| Sériový monitor | ✔ | ✔ | Interface B, volitelná rychlost, text / hex, uložení logu |
| Vstupní formáty `.bit` i `.bin` | ✔ | ✔ | Pro všechny operace (RAM, Flash, Verify). U `.bit` se načte hlavička (design, part, datum) a zobrazí se, data se převedou na raw bitstream; `.bin` se použije přímo |
| Log + průběh | ✔ | ✔ | CLI: progress bar, `--json` pro strojový výstup |
| Sloty souborů (až 8) | ✔ | ✔ | Viz 4.3 |

## 3. Architektura

Rust workspace, edice 2024, jeden výsledný binární soubor `eloader` (bez argumentů GUI, s argumenty CLI).

```
eLoader/
├─ crates/
│  ├─ eloader-ftdi/     # FTDI MPSSE, backendy: D2XX (dynamicky), nusb (USB přímo)
│  ├─ eloader-jtag/     # TAP state machine, shift IR/DR, frekvence, scan chain
│  ├─ eloader-core/     # desky, Xilinx 7-series konfigurace, bridge protokol, flash, verify, .bit parser
│  └─ eloader-serial/   # sériový monitor (crate serialport)
├─ app/                 # binárka eloader: CLI (clap) + GUI (eframe/egui)
├─ bridge/              # zdroje bridge bitstreamu (Verilog, XDC, Tcl), bin/ s hotovými bitstreamy
├─ dist/                # udev pravidlo, ikony, Info.plist, skripty balení
├─ docs/                # SPEC.md, BRIDGE.md, BUILD.md
└─ .github/workflows/   # CI: testy + release build pro všechny platformy
```

### 3.1 Vrstvy

1. **Transport (`eloader-ftdi`)** – trait `FtdiPort` (write, read, purge, set_bitmode, latency, …).
   - `D2xxPort`: `ftd2xx.dll` / `libftd2xx` načtená za běhu (`libloading`); výchozí na Windows.
   - `UsbPort`: přímý přístup přes `nusb` (čistý Rust, bez libusb); výchozí na Linux a macOS.
   - Volba `--backend d2xx|usb`, automatický fallback.
   - Nad tím `Mpsse` (clock divider, TCK/TDI/TMS příkazy, bufferování).
2. **JTAG (`eloader-jtag`)** – TAP stavy, `shift_ir`, `shift_dr` (s callbackem průběhu), `shift_*_with_check`.
   Testovatelné proti mock transportu.
3. **Core (`eloader-core`)**
   - `Board` (data z tabulky), detekce desek.
   - `Xilinx7`: `program_ram(bitstream)` = JPROGRAM → ISC_NOOP (čekání na INIT) → CFG_IN → JSTART, kontrola stavu (DONE).
   - `Bridge`: nahrání bridge bitstreamu (zabudovaný v binárce, `include_bytes!`) a protokol dle kap. 5.
   - `Flash`: JEDEC ID → tabulka flash (velikost, sektor, zvláštnosti jako SST26 globální odemčení `ULBPR 0x98`).
   - Operace jsou async-free (blokující) s průběhem přes callback a podporou zrušení (cancel token);
     GUI je volá ve vlákně na pozadí.
4. **App** – CLI a GUI nad stejným API core, sdílený logger.

### 3.2 Závislosti (návrh)

`eframe`/`egui`, `rfd` (dialog souborů), `clap`, `indicatif`, `nusb`, `libloading`, `serialport`,
`thiserror`/`anyhow`, `tracing`, `serde`/`toml`. Vše MIT/Apache-2.0 → kompatibilní s GPL-3.0.

## 4. Rozhraní

### 4.1 CLI

```
eloader                         # spustí GUI
eloader list [--json]           # seznam desek: index, typ, sériové číslo, backend
eloader info                    # IDCODE, Flash ID, velikost flash, verze bridge
eloader ram    <soubor.bin|.bit> | --slot <n>
eloader flash  <soubor.bin|.bit> | --slot <n> [--no-verify]
eloader verify <soubor.bin|.bit> | --slot <n>
eloader erase
eloader read   <výstup.bin> [--size <bajty>]
eloader serial [--baud 115200] [--hex] [--log <soubor>]
eloader slots  [set <n> <cesta> [--name <text>] | clear <n>]
eloader udev   install|print     # jen Linux

Společné volby:
  -b, --board <typ>        vynutí typ desky (jinak autodetekce)
  -d, --device <index|SN>  výběr desky, je-li jich víc (výchozí 0)
      --backend <d2xx|usb>
      --freq <Hz>          JTAG frekvence (výchozí dle operace)
      --json               strojově čitelný výstup
      --force              ignoruje nesoulad partu v hlavičce .bit (IDCODE se ověřuje vždy)
  -v, --verbose / -q, --quiet
```

Návratové kódy: 0 OK, 1 obecná chyba, 2 deska nenalezena, 3 nesouhlasí IDCODE / typ, 4 chyba verifikace, 5 zrušeno.

### 4.2 GUI (egui)

- **Jazyk: pouze angličtina** (GUI, CLI výpisy i chybové hlášky), bez lokalizace.
- **Hlavní okno**: výběr desky (rozbalovací seznam, automatické obnovení), výběr souboru (dialog + drag&drop,
  poslední soubory), tlačítka *Program RAM*, *Program Flash*, *Verify*, *Erase*, zaškrtávátko *Ověřit po zápisu*,
  průběh, tlačítko *Zrušit*, panel logu.
- Výběr souboru probíhá přes **sloty souborů** (kap. 4.3).
- **Záložka Sériový monitor**: port dle vybrané desky, rychlost, text/hex, odeslání řádku, vymazání, uložení.
- **Nastavení**: světlý/tmavý motiv, měřítko UI, výchozí backend. Ukládá se do konfiguračního
  souboru uživatele (`%APPDATA%`, `~/.config`, `~/Library/Application Support`).
- **O aplikaci**: verze, licence GPL-3.0, poděkování Alchitry (MIT/GPL kód), odkaz na zdrojové kódy.
- Při chybějícím přístupu k USB (Linux) dialog s nabídkou instalace udev pravidla.

### 4.3 Sloty souborů

- Až **8 slotů**, každý = cesta k `.bit`/`.bin` + volitelný krátký název (např. „Core 1.4 release“).
- V GUI seznam 8 řádků s přepínačem (radio button): jedním kliknutím se vybere slot, který použijí tlačítka
  *Program RAM / Flash / Verify*. U každého slotu tlačítko pro výběr souboru (i drag&drop na řádek) a vymazání.
- U slotu se zobrazí: název souboru, velikost, datum změny, u `.bit` part a design z hlavičky; varování, pokud soubor
  neexistuje nebo jeho part neodpovídá vybrané desce.
- Sloty a vybraný slot se ukládají do nastavení a po spuštění se obnoví.
- Soubor se načítá vždy znovu při spuštění operace (aktuální build z Vivada bez nového výběru).
- CLI: `eloader flash --slot <1-8>` (stejně `ram`, `verify`); `eloader slots` vypíše sloty,
  `eloader slots set <n> <cesta> [--name <text>]`, `eloader slots clear <n>`.

## 5. Bridge bitstream

Vlastní bridge (Vivado 2026.1) odvozený z `au-bridge` / `mb-bridge` (MIT). Detail v `docs/BRIDGE.md` (bude doplněn).

- Jeden zdroj RTL, varianty dle FPGA: piny a hodiny v `bridge/boards/<deska>.xdc`, projekt generuje Tcl skript
  (`bridge/build.tcl <deska>`), do gitu jen zdroje a výsledné `bridge/bin/*.bin`.
- Komunikace přes `BSCANE2` (USER1–USER4), flash přes `STARTUPE2` (CCLK) a SIO piny.
- **Protokol v2 (návrh)**:
  - `USER1` – příkazový registr: `opcode | adresa | délka`.
  - `USER2` – datový proud do flash (zápis přes FIFO, page program v bridge).
  - `USER3` – datový proud z flash (čtení pro verifikaci).
  - `USER4` – stav: busy, chyba, přetečení FIFO, verze protokolu, JEDEC ID.
  - Opcodes: `SPI_RAW` (obecná SPI transakce – ID, status, odemčení), `ERASE_4K(n)`, `ERASE_ALL`,
    `WRITE(addr,len)`, `READ(addr,len)`, `VERSION`.
- Logika specifická pro typ flash (odemčení, quad režim) je v aplikaci, bridge zůstává obecný.
- Loader při startu ověří verzi protokolu bridge.

## 6. Distribuce

- Přenosné soubory bez instalace, publikované jako GitHub Release:
  - `eloader-<ver>-windows-x64.zip`, `…-windows-arm64.zip` (`eloader.exe`)
  - `eloader-<ver>-linux-x64`, `…-linux-arm64` (statická binárka, případně AppImage)
  - `eloader-<ver>-macos-universal.zip` (`eLeMeNt Loader.app`)
- Bridge bitstreamy jsou uvnitř binárky.
- Windows: využívá ovladač FTDI ze systému (D2XX). Bez D2XX fallback na USB backend (vyžaduje WinUSB).
- Linux: `dist/99-eloader.rules` (přístup k FTDI pro skupinu `plugdev` / uaccess).
- Zatím bez podpisu – README popíše obejití SmartScreen / Gatekeeper.
- Verze aplikace = obsah souboru `VERSION` (zobrazena v GUI i `eloader --version`).

## 7. Kvalita

- Jednotkové testy: MPSSE příkazy, JTAG shift, parser `.bit`, protokol bridge – proti mock transportu.
- HW test matrix (ručně, checklist v `docs/TESTING.md`): každá deska × RAM / Flash / Verify / Erase × platforma.
- CI (GitHub Actions): `cargo fmt`, `clippy`, testy, release build pro všechny cíle.
- Každý zdrojový soubor s hlavičkou `SPDX-License-Identifier: GPL-3.0-only`; převzatý kód s původním copyrightem.

## 8. Rizika

| Riziko | Dopad | Opatření |
|---|---|---|
| macOS: systémový ovladač FTDI (AppleUSBFTDI / DEXT) může blokovat přímý přístup k interface A | USB backend na macOS nefunguje | Prototyp hned v 1. fázi; záložně D2XX pro macOS |
| Linux: `ftdi_sio` drží interface A | Nutné odpojit ovladač | `nusb` detach jen interface A, UART na B zůstane |
| Neznámé typy flash na Au V2 / Pt V2 | Bridge / tabulka flash | Číst JEDEC ID, tabulka flash v aplikaci |
| Velké bitstreamy (200T ≈ 9,7 MB) | Doba zápisu | Optimalizovat JTAG frekvenci a velikost bloků, měřit |
| Nepodepsané binárky | Varování OS | Návod; později podpis |
| Výjimku pro D2XX můžeme udělit jen k vlastnímu kódu, ne ke kódu převzatému z Alchitry V2 (GPL-3.0-only) | Licenční nejasnost u D2XX backendu | Části pro FTDI/JTAG odvozovat z MIT zdrojů (Alchitry-Loader) a vlastní práce, z GPL kódu V2 brát jen logiku nezávislou na D2XX; případně požádat Alchitry o souhlas |

## 9. Fáze

1. **Kostra**: workspace, CI, `eloader list` (detekce desek oběma backendy) – ověřit macOS/Linux přístup k USB.
2. **JTAG + RAM**: IDCODE, `info`, `ram` pro všechny desky.
3. **Bridge v2**: RTL + Tcl build pro všechny FPGA, `flash`, `erase`, `verify`, `read`.
4. **GUI**: hlavní okno, log, průběh, nastavení.
5. **Sériový monitor** (CLI + GUI).
6. **Release**: balení pro všechny platformy, README, udev, GitHub Release.
7. Později: eLeMeNt HW.

## 10. Otevřené otázky

- Přesné FTDI popisy a typy flash Alchitry desek (ověřit na HW / v EEPROM).
- RetroCoreX: přesný popis produktu v EEPROM FTDI.
- IDCODE MB03+ Ultimate na HW.
- Inspirace / reference: projekt *openFPGALoader* (spiOverJtag bridge pro mnoho FPGA) – prověřit licenci a použitelnost.

---

Licence projektu: GPL-3.0-only (kvůli kódu z Alchitry Labs V2, který je GPL-3.0-only) s výjimkou pro linkování s FTDI D2XX. Části odvozené z Alchitry Loader / au-bridge
(MIT, © 2019 Alchitry) a Alchitry Labs V2 / Alchitry-Interface (GPL-3.0, © Alchitry).
