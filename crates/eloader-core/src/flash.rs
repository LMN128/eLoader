// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! SPI flash programming through the eLeMeNt Loader bridge (docs/BRIDGE.md).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eloader_jtag::Jtag;
use serde::Serialize;

use crate::detect::DetectedBoard;
use crate::xilinx::{self, instr};
use crate::{Error, Result};

/// Embedded bridge bitstreams: every `bridge/bin/<variant>.bin` (see build.rs).
const BRIDGES: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/bridges.rs"));

/// Bridge ID register: "ELB" + protocol version.
const BRIDGE_ID_MAGIC: u32 = 0x454C_4200;
const BRIDGE_PROTOCOL: u8 = 1;

/// Default upper limit of the JTAG clock for flash operations.
pub const DEFAULT_MAX_FREQ_HZ: u32 = 30_000_000;
/// JTAG clock for bridge loading (RAM programming).
pub const BRIDGE_LOAD_FREQ_HZ: u32 = 30_000_000;
/// SPI clock for transactions that read MISO (TDO round trip limits the speed).
pub const SPI_READ_FREQ_HZ: u32 = 10_000_000;
/// SPI clock for write-only transactions (erase / program commands).
pub const SPI_WRITE_FREQ_HZ: u32 = 30_000_000;
/// Check the flash status after this many paced page programs.
const PAGES_PER_STATUS_CHECK: usize = 64;

const PAGE_SIZE: usize = 256;
const SECTOR_SIZE: usize = 4096;
const BLOCK_SIZE: usize = 64 * 1024;
/// Bytes per read transaction.
const READ_CHUNK: usize = 64 * 1024;

mod cmd {
    pub const WRSR: u8 = 0x01;
    pub const PAGE_PROGRAM: u8 = 0x02;
    pub const READ: u8 = 0x03;
    pub const RDSR: u8 = 0x05;
    pub const WREN: u8 = 0x06;
    pub const SECTOR_ERASE_4K: u8 = 0x20;
    pub const BLOCK_ERASE_64K: u8 = 0xD8;
    pub const ULBPR: u8 = 0x98; // SST26: global block protection unlock
    pub const JEDEC_ID: u8 = 0x9F;
    pub const CHIP_ERASE: u8 = 0xC7;
    pub const NOP: u8 = 0xFF;
}

/// Embedded bitstream of a bridge variant.
fn bridge_image(name: &str) -> Option<&'static [u8]> {
    BRIDGES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, data)| *data)
}

/// Progress phases reported to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Bridge,
    Erase,
    Write,
    Verify,
    Read,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Phase::Bridge => "Bridge",
            Phase::Erase => "Erase",
            Phase::Write => "Write",
            Phase::Verify => "Verify",
            Phase::Read => "Read",
        }
    }
}

/// Progress callback: phase, done, total (bytes or steps).
pub type Progress<'a> = &'a mut dyn FnMut(Phase, usize, usize);

/// Detected flash chip.
#[derive(Debug, Clone, Serialize)]
pub struct FlashInfo {
    pub jedec_id: [u8; 3],
    pub manufacturer: &'static str,
    pub size: usize,
    /// SST26 family: needs ULBPR to clear the block protection.
    pub sst26: bool,
    /// Read-data delay (bits) found during calibration.
    pub read_offset: usize,
    /// Worst-case page program time (datasheet), used to pace writes without polling.
    pub page_program_us: u32,
}

impl FlashInfo {
    pub fn describe(&self) -> String {
        format!(
            "{} {:02X} {:02X} {:02X}, {} MB",
            self.manufacturer,
            self.jedec_id[0],
            self.jedec_id[1],
            self.jedec_id[2],
            self.size as f64 / (1024.0 * 1024.0)
        )
    }
}

fn manufacturer_name(id: u8) -> &'static str {
    match id {
        0xBF => "Microchip/SST",
        0xEF => "Winbond",
        0x20 => "Micron",
        0xC2 => "Macronix",
        0x9D => "ISSI",
        0x01 => "Infineon/Spansion",
        0xC8 => "GigaDevice",
        0x1F => "Adesto",
        _ => "Unknown",
    }
}

/// Maximum page program time from the datasheets (conservative default for unknown parts).
fn page_program_time_us(id: [u8; 3]) -> u32 {
    match id[0] {
        0xBF => 1_500, // SST26VF: 1.5 ms max
        0xEF => 3_000, // Winbond W25Q: 3 ms max
        0xC2 => 3_000, // Macronix MX25L: 3 ms max (typ. 0.7)
        _ => 5_000,    // Micron / ISSI / others: up to 5 ms
    }
}

fn flash_size(id: [u8; 3]) -> Option<usize> {
    if id[0] == 0xBF && id[1] == 0x26 {
        // SST26VF0xxB: 41 = 16 Mbit, 42 = 32 Mbit, 43 = 64 Mbit
        return match id[2] {
            0x41 => Some(2 << 20),
            0x42 => Some(4 << 20),
            0x43 => Some(8 << 20),
            _ => None,
        };
    }
    // Most vendors encode the size as 2^n bytes.
    (0x10..=0x20).contains(&id[2]).then(|| 1usize << id[2])
}

/// The bridge loaded into an FPGA, with the USER1 SPI pass-through selected.
pub struct Bridge {
    jtag: Jtag,
    read_offset: usize,
    /// SPI clock for write-only transactions.
    write_hz: u32,
    /// SPI clock for transactions that read MISO.
    read_hz: u32,
}

/// Build the time-ordered TDI bytes for MOSI bytes (sent MSB first) plus `extra` bits of 1s.
fn mosi_bits(bytes: &[u8], extra: usize) -> (usize, Vec<u8>) {
    let bits = bytes.len() * 8 + extra;
    let mut tdi = vec![0xFFu8; bits.div_ceil(8)];
    for (i, b) in bytes.iter().enumerate() {
        // Time bit t = i*8 + k carries bit (7-k) of the byte: that is a bit reversal.
        tdi[i] = b.reverse_bits();
    }
    (bits, tdi)
}

/// Extract `count` bytes (MSB first) starting at SPI bit `start` from time-ordered TDO.
fn miso_bytes(tdo: &[u8], start: usize, count: usize) -> Vec<u8> {
    let bit = |t: usize| (tdo[t / 8] >> (t % 8)) & 1;
    (0..count)
        .map(|i| (0..8).fold(0u8, |acc, k| (acc << 1) | bit(start + i * 8 + k)))
        .collect()
}

impl Bridge {
    /// Load the bridge for `board` and check its ID register.
    /// `max_hz` caps every JTAG clock used (bridge load, SPI reads and writes).
    pub fn open(
        board: &DetectedBoard,
        mut jtag: Jtag,
        max_hz: u32,
        progress: Progress,
    ) -> Result<Bridge> {
        let max_hz = max_hz.max(1_000_000);
        let Some(info) = board.board else {
            return Err(Error::Other(
                "flash programming needs a known board type".into(),
            ));
        };
        let image = bridge_image(info.bridge)
            .or_else(|| info.bridge_fallback.and_then(bridge_image))
            .ok_or_else(|| Error::Other(format!("no bridge bitstream '{}'", info.bridge)))?;

        jtag.set_frequency(BRIDGE_LOAD_FREQ_HZ.min(max_hz))?;
        let total = image.len();
        xilinx::program_ram(&mut jtag, image, |n| progress(Phase::Bridge, n, total))?;

        jtag.set_frequency(SPI_READ_FREQ_HZ.min(max_hz))?;
        jtag.shift_ir(xilinx::IR_LEN, &[instr::USER2])?;
        let id = jtag.shift_dr_read(32, &[0; 4])?;
        let id = u32::from_le_bytes([id[0], id[1], id[2], id[3]]);
        if id & 0xFFFF_FF00 != BRIDGE_ID_MAGIC {
            return Err(Error::Other(format!("bridge did not answer (ID {id:08X})")));
        }
        if (id & 0xFF) as u8 != BRIDGE_PROTOCOL {
            return Err(Error::Other(format!(
                "unsupported bridge protocol version {}",
                id & 0xFF
            )));
        }

        jtag.shift_ir(xilinx::IR_LEN, &[instr::USER1])?;
        let mut bridge = Bridge {
            jtag,
            read_offset: 1,
            write_hz: SPI_WRITE_FREQ_HZ.min(max_hz),
            read_hz: SPI_READ_FREQ_HZ.min(max_hz),
        };
        // STARTUPE2 swallows the first clock edges: send dummy transactions first.
        bridge.write(&[cmd::NOP])?;
        bridge.write(&[cmd::NOP])?;
        Ok(bridge)
    }

    /// The JTAG connection (used by [`crate::nor`] for the USER3 chain).
    pub(crate) fn jtag(&mut self) -> &mut Jtag {
        &mut self.jtag
    }

    /// Upper limit of the JTAG clock chosen by the caller.
    pub(crate) fn max_hz(&self) -> u32 {
        self.write_hz.max(self.read_hz)
    }

    fn set_clock(&mut self, hz: u32) -> Result<()> {
        if self.jtag.frequency() != hz {
            self.jtag.set_frequency(hz)?;
        }
        Ok(())
    }

    /// One SPI transaction without reading (queued, no USB round trip).
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.set_clock(self.write_hz)?;
        let (bits, tdi) = mosi_bits(bytes, 0);
        self.jtag.shift_dr(bits, &tdi, |_| {})?;
        Ok(())
    }

    /// Wait `us` microseconds by clocking TCK in Run-Test/Idle (chip select stays high).
    /// The delay is executed by the FTDI chip, so it costs no USB round trip.
    fn delay_us(&mut self, us: u32) -> Result<()> {
        let clocks = (self.jtag.frequency() as u64 * us as u64 / 1_000_000) as u32;
        self.jtag.idle_clocks(clocks.max(8))?;
        Ok(())
    }

    /// One SPI transaction: send `bytes`, then clock `read_len` bytes in.
    fn transfer(&mut self, bytes: &[u8], read_len: usize) -> Result<Vec<u8>> {
        self.set_clock(self.read_hz)?;
        let mut out = bytes.to_vec();
        out.resize(bytes.len() + read_len, 0xFF);
        let (bits, tdi) = mosi_bits(&out, self.read_offset);
        let tdo = self.jtag.shift_dr_read(bits, &tdi)?;
        Ok(miso_bytes(
            &tdo,
            bytes.len() * 8 + self.read_offset,
            read_len,
        ))
    }

    fn read_jedec(&mut self) -> Result<[u8; 3]> {
        let id = self.transfer(&[cmd::JEDEC_ID], 3)?;
        Ok([id[0], id[1], id[2]])
    }

    /// Find the MISO delay and identify the flash.
    pub fn identify(&mut self) -> Result<FlashInfo> {
        let mut seen = Vec::new();
        for offset in [1, 0, 2] {
            self.read_offset = offset;
            let a = self.read_jedec()?;
            let b = self.read_jedec()?;
            seen.push(format!(
                "offset {offset}: {:02X}{:02X}{:02X}",
                a[0], a[1], a[2]
            ));
            if a == b && a[0] != 0x00 && a[0] != 0xFF && flash_size(a).is_some() {
                return Ok(FlashInfo {
                    jedec_id: a,
                    manufacturer: manufacturer_name(a[0]),
                    size: flash_size(a).unwrap(),
                    sst26: a[0] == 0xBF && a[1] == 0x26,
                    read_offset: offset,
                    page_program_us: page_program_time_us(a),
                });
            }
        }
        Err(Error::Other(format!(
            "no SPI flash detected ({})",
            seen.join(", ")
        )))
    }

    fn status(&mut self) -> Result<u8> {
        Ok(self.transfer(&[cmd::RDSR], 1)?[0])
    }

    fn wait_ready(&mut self, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        loop {
            if self.status()? & 0x01 == 0 {
                return Ok(());
            }
            if start.elapsed() > timeout {
                return Err(Error::Other("flash stays busy (timeout)".into()));
            }
        }
    }

    /// Clear write protection.
    pub fn unlock(&mut self, flash: &FlashInfo) -> Result<()> {
        if flash.sst26 {
            self.write(&[cmd::WREN])?;
            self.write(&[cmd::ULBPR])?;
        } else if self.status()? & 0x3C != 0 {
            self.write(&[cmd::WREN])?;
            self.write(&[cmd::WRSR, 0x00])?;
        }
        self.wait_ready(Duration::from_secs(1))
    }

    /// Erase the whole chip.
    pub fn erase_chip(&mut self, progress: Progress) -> Result<()> {
        progress(Phase::Erase, 0, 1);
        self.write(&[cmd::WREN])?;
        self.write(&[cmd::CHIP_ERASE])?;
        self.wait_ready(Duration::from_secs(400))?;
        progress(Phase::Erase, 1, 1);
        Ok(())
    }

    /// Erase the range `0..len`: 64 KB blocks where possible, 4 KB sectors elsewhere.
    ///
    /// SST26 parts have smaller (8 / 32 KB) protection blocks in the first and last
    /// 64 KB, so those areas are always erased with 4 KB sectors.
    pub fn erase_range(
        &mut self,
        flash: &FlashInfo,
        len: usize,
        progress: Progress,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let end = len.div_ceil(SECTOR_SIZE) * SECTOR_SIZE;
        for (addr, size) in erase_plan(flash, len) {
            check_cancel(cancel)?;
            let a = addr as u32;
            let op = if size == BLOCK_SIZE {
                cmd::BLOCK_ERASE_64K
            } else {
                cmd::SECTOR_ERASE_4K
            };
            self.write(&[cmd::WREN])?;
            self.write(&[op, (a >> 16) as u8, (a >> 8) as u8, a as u8])?;
            self.wait_ready(Duration::from_secs(5))?;
            progress(Phase::Erase, addr + size, end);
        }
        Ok(())
    }

    /// Program `data` from address 0 (the range must be erased).
    ///
    /// Pages are paced with the datasheet page program time (executed by the FTDI chip)
    /// instead of polling the status register after every page; the status is checked
    /// every few pages and at the end, and the verify pass catches any failure.
    pub fn program(
        &mut self,
        flash: &FlashInfo,
        data: &[u8],
        progress: Progress,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let mut since_check = 0;
        for (i, page) in data.chunks(PAGE_SIZE).enumerate() {
            check_cancel(cancel)?;
            if page.iter().all(|&b| b == 0xFF) {
                continue; // erased already
            }
            let a = (i * PAGE_SIZE) as u32;
            let mut tx = vec![cmd::PAGE_PROGRAM, (a >> 16) as u8, (a >> 8) as u8, a as u8];
            tx.extend_from_slice(page);
            self.write(&[cmd::WREN])?;
            self.write(&tx)?;
            self.delay_us(flash.page_program_us)?;
            since_check += 1;
            if since_check >= PAGES_PER_STATUS_CHECK {
                since_check = 0;
                self.wait_ready(Duration::from_millis(100))?;
                progress(
                    Phase::Write,
                    (i * PAGE_SIZE + page.len()).min(data.len()),
                    data.len(),
                );
            }
        }
        self.wait_ready(Duration::from_millis(100))?;
        progress(Phase::Write, data.len(), data.len());
        Ok(())
    }

    /// Read `len` bytes from address 0.
    pub fn read(
        &mut self,
        len: usize,
        phase: Phase,
        progress: Progress,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            check_cancel(cancel)?;
            let a = out.len() as u32;
            let n = (len - out.len()).min(READ_CHUNK);
            let chunk = self.transfer(&[cmd::READ, (a >> 16) as u8, (a >> 8) as u8, a as u8], n)?;
            out.extend_from_slice(&chunk);
            progress(phase, out.len(), len);
        }
        Ok(out)
    }

    /// Compare the flash content with `data`; returns the first differing address.
    pub fn verify(&mut self, data: &[u8], progress: Progress, cancel: &AtomicBool) -> Result<()> {
        let content = self.read(data.len(), Phase::Verify, progress, cancel)?;
        match content.iter().zip(data).position(|(a, b)| a != b) {
            None => Ok(()),
            Some(addr) => Err(Error::VerifyFailed {
                address: addr,
                expected: data[addr],
                read: content[addr],
            }),
        }
    }

    /// Reboot the FPGA from flash and report whether DONE came up.
    pub fn reboot(mut self) -> Result<bool> {
        xilinx::reboot(&mut self.jtag)?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(100));
            let status = xilinx::instruction(&mut self.jtag, instr::BYPASS)?;
            if status & xilinx::IR_CAPTURE_DONE != 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Erase steps (address, size) covering `0..len`.
fn erase_plan(flash: &FlashInfo, len: usize) -> Vec<(usize, usize)> {
    let end = len.div_ceil(SECTOR_SIZE) * SECTOR_SIZE;
    let mut steps = Vec::new();
    let mut a = 0usize;
    while a < end {
        let block_ok = a.is_multiple_of(BLOCK_SIZE)
            && a + BLOCK_SIZE <= end
            && !(flash.sst26 && (a < BLOCK_SIZE || a + BLOCK_SIZE > flash.size - BLOCK_SIZE));
        let size = if block_ok { BLOCK_SIZE } else { SECTOR_SIZE };
        steps.push((a, size));
        a += size;
    }
    steps
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridges_are_embedded() {
        for (name, data) in BRIDGES {
            let b = crate::bitfile::Bitstream::parse(data.to_vec())
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(b.header.is_none());
        }
        for board in crate::BOARDS {
            assert!(
                bridge_image(board.bridge)
                    .or_else(|| board.bridge_fallback.and_then(bridge_image))
                    .is_some(),
                "{} has no bridge",
                board.id
            );
        }
    }

    #[test]
    fn bit_ordering() {
        // 0x9F is sent MSB first: time bits 1,0,0,1,1,1,1,1.
        let (bits, tdi) = mosi_bits(&[0x9F], 1);
        assert_eq!(bits, 9);
        assert_eq!(tdi[0], 0b1111_1001);
        // A MISO byte 0xBF delayed by 1 bit after an 8-bit command.
        let mut tdo = vec![0u8; 3];
        let byte = 0xBFu8;
        for k in 0..8 {
            let t = 8 + 1 + k;
            if (byte >> (7 - k)) & 1 == 1 {
                tdo[t / 8] |= 1 << (t % 8);
            }
        }
        assert_eq!(miso_bytes(&tdo, 9, 1), vec![0xBF]);
    }

    #[test]
    fn erase_plan_uses_blocks() {
        let sst = FlashInfo {
            jedec_id: [0xBF, 0x26, 0x43],
            manufacturer: "Microchip/SST",
            size: 8 << 20,
            sst26: true,
            read_offset: 1,
            page_program_us: 1500,
        };
        let plan = erase_plan(&sst, 2_856_996);
        // First 64 KB in 4 KB sectors, then 64 KB blocks, tail in sectors.
        assert!(plan[..16].iter().all(|&(_, s)| s == SECTOR_SIZE));
        assert_eq!(plan[16], (BLOCK_SIZE, BLOCK_SIZE));
        let covered: usize = plan.iter().map(|&(_, s)| s).sum();
        assert_eq!(covered, 2_856_996usize.div_ceil(SECTOR_SIZE) * SECTOR_SIZE);
        // Contiguous.
        assert!(plan.windows(2).all(|w| w[0].0 + w[0].1 == w[1].0));
        assert!(plan.len() < 80, "{} steps", plan.len());
    }

    #[test]
    fn sizes() {
        assert_eq!(flash_size([0xBF, 0x26, 0x43]), Some(8 << 20));
        assert_eq!(flash_size([0xEF, 0x40, 0x18]), Some(16 << 20));
        assert_eq!(flash_size([0x00, 0x00, 0x00]), None);
    }
}
