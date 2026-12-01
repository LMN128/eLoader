// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 8BC
//
//! SPI flash programming through the eLeMeNt Loader bridge (docs/BRIDGE.md).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eloader_jtag::Jtag;
use serde::Serialize;

use crate::detect::DetectedBoard;
use crate::xilinx::{self, instr};
use crate::{Error, Result};

/// Embedded bridge bitstreams (built by `bridge/build.tcl`).
const BRIDGES: &[(&str, &[u8])] = &[
    (
        "a35t_256",
        include_bytes!("../../../bridge/bin/a35t_256.bin"),
    ),
    (
        "a50t_256",
        include_bytes!("../../../bridge/bin/a50t_256.bin"),
    ),
    (
        "a100t_256",
        include_bytes!("../../../bridge/bin/a100t_256.bin"),
    ),
    (
        "a100t_484",
        include_bytes!("../../../bridge/bin/a100t_484.bin"),
    ),
    (
        "a200t_484",
        include_bytes!("../../../bridge/bin/a200t_484.bin"),
    ),
    ("s50_484", include_bytes!("../../../bridge/bin/s50_484.bin")),
];

/// Bridge ID register: "ELB" + protocol version.
const BRIDGE_ID_MAGIC: u32 = 0x454C_4200;
const BRIDGE_PROTOCOL: u8 = 1;

/// JTAG clock for bridge loading (RAM programming) and for SPI transactions.
pub const BRIDGE_LOAD_FREQ_HZ: u32 = 30_000_000;
pub const SPI_FREQ_HZ: u32 = 10_000_000;

const PAGE_SIZE: usize = 256;
const SECTOR_SIZE: usize = 4096;
/// Bytes per read transaction.
const READ_CHUNK: usize = 64 * 1024;

mod cmd {
    pub const WRSR: u8 = 0x01;
    pub const PAGE_PROGRAM: u8 = 0x02;
    pub const READ: u8 = 0x03;
    pub const RDSR: u8 = 0x05;
    pub const WREN: u8 = 0x06;
    pub const SECTOR_ERASE_4K: u8 = 0x20;
    pub const ULBPR: u8 = 0x98; // SST26: global block protection unlock
    pub const JEDEC_ID: u8 = 0x9F;
    pub const CHIP_ERASE: u8 = 0xC7;
    pub const NOP: u8 = 0xFF;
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
    pub fn open(board: &DetectedBoard, mut jtag: Jtag, progress: Progress) -> Result<Bridge> {
        let Some(info) = board.board else {
            return Err(Error::Other(
                "flash programming needs a known board type".into(),
            ));
        };
        let image = BRIDGES
            .iter()
            .find(|(name, _)| *name == info.bridge)
            .map(|(_, data)| *data)
            .ok_or_else(|| Error::Other(format!("no bridge bitstream '{}'", info.bridge)))?;

        jtag.set_frequency(BRIDGE_LOAD_FREQ_HZ)?;
        let total = image.len();
        xilinx::program_ram(&mut jtag, image, |n| progress(Phase::Bridge, n, total))?;

        jtag.set_frequency(SPI_FREQ_HZ)?;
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
        };
        // STARTUPE2 swallows the first clock edges: send dummy transactions first.
        bridge.write(&[cmd::NOP])?;
        bridge.write(&[cmd::NOP])?;
        Ok(bridge)
    }

    /// One SPI transaction without reading.
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let (bits, tdi) = mosi_bits(bytes, 0);
        self.jtag.shift_dr(bits, &tdi, |_| {})?;
        Ok(())
    }

    /// One SPI transaction: send `bytes`, then clock `read_len` bytes in.
    fn transfer(&mut self, bytes: &[u8], read_len: usize) -> Result<Vec<u8>> {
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

    /// Erase the 4 KB sectors covering `len` bytes from address 0.
    pub fn erase_range(
        &mut self,
        len: usize,
        progress: Progress,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let sectors = len.div_ceil(SECTOR_SIZE);
        for s in 0..sectors {
            check_cancel(cancel)?;
            let a = (s * SECTOR_SIZE) as u32;
            self.write(&[cmd::WREN])?;
            self.write(&[
                cmd::SECTOR_ERASE_4K,
                (a >> 16) as u8,
                (a >> 8) as u8,
                a as u8,
            ])?;
            self.wait_ready(Duration::from_secs(2))?;
            progress(Phase::Erase, s + 1, sectors);
        }
        Ok(())
    }

    /// Program `data` from address 0 (the range must be erased).
    pub fn program(&mut self, data: &[u8], progress: Progress, cancel: &AtomicBool) -> Result<()> {
        for (i, page) in data.chunks(PAGE_SIZE).enumerate() {
            check_cancel(cancel)?;
            let a = (i * PAGE_SIZE) as u32;
            if page.iter().all(|&b| b == 0xFF) {
                continue; // erased already
            }
            let mut tx = vec![cmd::PAGE_PROGRAM, (a >> 16) as u8, (a >> 8) as u8, a as u8];
            tx.extend_from_slice(page);
            self.write(&[cmd::WREN])?;
            self.write(&tx)?;
            self.wait_ready(Duration::from_millis(100))?;
            progress(
                Phase::Write,
                (i * PAGE_SIZE + page.len()).min(data.len()),
                data.len(),
            );
        }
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
                BRIDGES.iter().any(|(n, _)| *n == board.bridge),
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
    fn sizes() {
        assert_eq!(flash_size([0xBF, 0x26, 0x43]), Some(8 << 20));
        assert_eq!(flash_size([0xEF, 0x40, 0x18]), Some(16 << 20));
        assert_eq!(flash_size([0x00, 0x00, 0x00]), None);
    }
}
