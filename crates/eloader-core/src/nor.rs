// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! Parallel x16 NOR flash (SST39VF160x / SST39VF320x) behind the bridge's USER3 chain.
//!
//! Used on RetroCoreX (FLASH1). The bridge performs single bus cycles on command; the
//! timing of the flash (program / erase times) is kept by the loader. See docs/BRIDGE.md.
//!
//! Files map to the flash in little-endian word order: byte `2n` is DQ7..DQ0 and byte
//! `2n + 1` is DQ15..DQ8 of word `n`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::flash::{Bridge, Phase, Progress};
use crate::xilinx;
use crate::{Error, Result};

/// USER3 instruction of 7-series FPGAs.
const USER3: u8 = 0x22;
/// Length of the bridge's USER3 command register.
const DR_BITS: usize = 48;
/// Value in bits 47..32 of the captured register when the bridge has the NOR interface.
const MAGIC: u16 = 0x4E52;

mod op {
    pub const NOP: u8 = 0;
    pub const SET_ADDR: u8 = 1;
    pub const READ: u8 = 2;
    pub const WRITE: u8 = 3;
    pub const PROGRAM: u8 = 4;
}

/// TCK clocks the bridge needs to finish an operation (see eloader_bridge.v).
const READ_CLOCKS: u32 = 10;
const WRITE_CLOCKS: u32 = 10;
const PROGRAM_CLOCKS: u32 = 32;
/// Word-Program time (datasheet maximum 10 µs) plus margin.
const WORD_PROGRAM_US: u32 = 12;
/// JTAG clocks: TDO is read back for reads, writes only need the bus timing.
const READ_FREQ_HZ: u32 = 15_000_000;
const WRITE_FREQ_HZ: u32 = 30_000_000;
/// Words read per USB round trip.
const READ_BATCH: usize = 256;
/// Sector (2 KWord) used for erasing.
const SECTOR_WORDS: usize = 2048;

/// Supported chips: manufacturer 0x00BF (SST / Microchip).
const CHIPS: &[(u16, &str, usize)] = &[
    (0x234F, "SST39VF1601C", 1 << 20),
    (0x234E, "SST39VF1602C", 1 << 20),
    (0x235F, "SST39VF3201C", 2 << 20),
    (0x235E, "SST39VF3202C", 2 << 20),
    (0x234B, "SST39VF1601", 1 << 20),
    (0x234A, "SST39VF1602", 1 << 20),
    (0x235B, "SST39VF3201", 2 << 20),
    (0x235A, "SST39VF3202", 2 << 20),
];

/// Identified NOR flash.
#[derive(Debug, Clone, Copy)]
pub struct NorInfo {
    pub manufacturer: u16,
    pub device: u16,
    pub name: &'static str,
    /// Size in 16-bit words.
    pub words: usize,
}

impl NorInfo {
    /// Size in bytes.
    pub fn bytes(&self) -> usize {
        self.words * 2
    }

    pub fn describe(&self) -> String {
        format!(
            "{} ({:04X}/{:04X}), {} MB",
            self.name,
            self.manufacturer,
            self.device,
            self.bytes() >> 20
        )
    }
}

/// Status captured from the bridge.
#[derive(Debug, Clone, Copy)]
struct Status {
    data: u16,
    ready: bool,
    busy: bool,
    magic: u16,
}

fn command(op: u8, addr: u32, data: u16) -> [u8; 6] {
    let v: u64 = (op as u64 & 0xF) | ((addr as u64 & 0xFF_FFFF) << 4) | ((data as u64) << 28);
    let b = v.to_le_bytes();
    [b[0], b[1], b[2], b[3], b[4], b[5]]
}

fn status(raw: &[u8]) -> Status {
    let mut b = [0u8; 8];
    b[..6].copy_from_slice(&raw[..6]);
    let v = u64::from_le_bytes(b);
    Status {
        data: v as u16,
        ready: v >> 16 & 1 != 0,
        busy: v >> 17 & 1 != 0,
        magic: (v >> 32) as u16,
    }
}

/// Access to the NOR flash through a loaded bridge.
pub struct Nor<'a> {
    bridge: &'a mut Bridge,
    max_hz: u32,
}

impl<'a> Nor<'a> {
    /// Select USER3 and check that the bridge has the NOR interface.
    pub fn open(bridge: &'a mut Bridge) -> Result<Nor<'a>> {
        let max_hz = bridge.max_hz();
        let mut nor = Nor { bridge, max_hz };
        nor.set_clock(READ_FREQ_HZ)?;
        nor.bridge.jtag().shift_ir(xilinx::IR_LEN, &[USER3])?;
        let st = nor.nop_status()?;
        if st.magic != MAGIC {
            return Err(Error::Other(
                "the bridge has no parallel flash interface (bridge/bin/rcx.bin not built?)".into(),
            ));
        }
        Ok(nor)
    }

    fn set_clock(&mut self, hz: u32) -> Result<()> {
        let hz = hz.min(self.max_hz);
        let jtag = self.bridge.jtag();
        if jtag.frequency() != hz {
            jtag.set_frequency(hz)?;
        }
        Ok(())
    }

    /// Send a command without reading and give the bridge `clocks` TCK cycles.
    fn exec(&mut self, op: u8, addr: u32, data: u16, clocks: u32) -> Result<()> {
        let jtag = self.bridge.jtag();
        jtag.shift_dr(DR_BITS, &command(op, addr, data), |_| {})?;
        jtag.idle_clocks(clocks)?;
        Ok(())
    }

    fn nop_status(&mut self) -> Result<Status> {
        let jtag = self.bridge.jtag();
        let raw = jtag.shift_dr_read(DR_BITS, &command(op::NOP, 0, 0))?;
        Ok(status(&raw))
    }

    fn write_cycle(&mut self, addr: u32, data: u16) -> Result<()> {
        self.exec(op::WRITE, addr, data, WRITE_CLOCKS)
    }

    fn unlock(&mut self) -> Result<()> {
        self.write_cycle(0x555, 0xAA)?;
        self.write_cycle(0x2AA, 0x55)
    }

    /// Read `count` words from `start`.
    pub fn read(
        &mut self,
        start: usize,
        count: usize,
        phase: Phase,
        progress: Progress,
        cancel: &AtomicBool,
    ) -> Result<Vec<u16>> {
        self.set_clock(READ_FREQ_HZ)?;
        self.exec(op::SET_ADDR, start as u32, 0, 2)?;
        let mut out = Vec::with_capacity(count);
        while out.len() < count {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let n = (count - out.len()).min(READ_BATCH);
            let jtag = self.bridge.jtag();
            // Each scan captures the word read by the previous command.
            for _ in 0..n {
                jtag.queue_dr_read(DR_BITS, &command(op::READ, 0, 0))?;
                jtag.idle_clocks(READ_CLOCKS)?;
            }
            jtag.queue_dr_read(DR_BITS, &command(op::NOP, 0, 0))?;
            let results = jtag.take_reads()?;
            out.extend(results[1..].iter().map(|r| status(r).data));
            progress(phase, out.len() * 2, count * 2);
        }
        Ok(out)
    }

    /// Read the manufacturer and device ID (Software ID mode).
    pub fn identify(&mut self) -> Result<NorInfo> {
        self.set_clock(WRITE_FREQ_HZ)?;
        self.unlock()?;
        self.write_cycle(0x555, 0x90)?;
        let mut none = |_: Phase, _: usize, _: usize| {};
        let id = self.read(0, 2, Phase::Read, &mut none, &AtomicBool::new(false))?;
        self.set_clock(WRITE_FREQ_HZ)?;
        self.write_cycle(0, 0xF0)?; // exit Software ID mode
        let (manufacturer, device) = (id[0], id[1]);
        let chip = CHIPS.iter().find(|(d, _, _)| *d == device);
        match (manufacturer, chip) {
            (0x00BF, Some(&(_, name, words))) => Ok(NorInfo {
                manufacturer,
                device,
                name,
                words,
            }),
            _ => Err(Error::Other(format!(
                "unknown parallel flash (manufacturer {manufacturer:04X}, device {device:04X})"
            ))),
        }
    }

    /// Wait until an erase has finished (DQ6 stops toggling).
    fn wait_erase(&mut self, addr: usize, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        let mut none = |_: Phase, _: usize, _: usize| {};
        let cancel = AtomicBool::new(false);
        loop {
            let r = self.read(addr, 2, Phase::Erase, &mut none, &cancel)?;
            if (r[0] ^ r[1]) & 0x40 == 0 {
                return Ok(());
            }
            if start.elapsed() > timeout {
                let ryby = if self.nop_status()?.ready {
                    "ready"
                } else {
                    "busy"
                };
                return Err(Error::Other(format!(
                    "parallel flash erase timeout (RY/BY#: {ryby})"
                )));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Erase the whole chip.
    pub fn erase_chip(&mut self) -> Result<()> {
        self.set_clock(WRITE_FREQ_HZ)?;
        self.unlock()?;
        self.write_cycle(0x555, 0x80)?;
        self.unlock()?;
        self.write_cycle(0x555, 0x10)?;
        self.bridge.jtag().flush()?;
        self.wait_erase(0, Duration::from_secs(2))
    }

    /// Erase the 2 KWord sectors covering words `0..words`.
    pub fn erase_sectors(
        &mut self,
        words: usize,
        progress: Progress,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let sectors = words.div_ceil(SECTOR_WORDS);
        for s in 0..sectors {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let addr = s * SECTOR_WORDS;
            self.set_clock(WRITE_FREQ_HZ)?;
            self.unlock()?;
            self.write_cycle(0x555, 0x80)?;
            self.unlock()?;
            self.write_cycle(addr as u32, 0x50)?; // Sector-Erase (SST: 50h)
            self.bridge.jtag().flush()?;
            self.wait_erase(addr, Duration::from_millis(500))?;
            progress(Phase::Erase, s + 1, sectors);
        }
        Ok(())
    }

    /// Program `data` from word 0 (the range must be erased); 0xFFFF words are skipped.
    pub fn program(&mut self, data: &[u16], progress: Progress, cancel: &AtomicBool) -> Result<()> {
        self.set_clock(WRITE_FREQ_HZ)?;
        let freq = self.bridge.jtag().frequency();
        let wait = PROGRAM_CLOCKS + (freq as u64 * WORD_PROGRAM_US as u64 / 1_000_000) as u32;
        let mut counter: Option<usize> = None;
        for (i, &word) in data.iter().enumerate() {
            if word == 0xFFFF {
                continue;
            }
            if counter != Some(i) {
                self.exec(op::SET_ADDR, i as u32, 0, 2)?;
            }
            self.exec(op::PROGRAM, 0, word, wait)?;
            counter = Some(i + 1);
            if i % 1024 == 0 {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                progress(Phase::Write, i * 2, data.len() * 2);
                // Make sure the bridge keeps up (and the USB link is alive).
                if self.nop_status()?.busy {
                    return Err(Error::Other("parallel flash bridge stays busy".into()));
                }
            }
        }
        self.bridge.jtag().flush()?;
        progress(Phase::Write, data.len() * 2, data.len() * 2);
        Ok(())
    }
}

/// Bytes of a file as flash words (little-endian, odd length padded with 0xFF).
pub fn bytes_to_words(data: &[u8]) -> Vec<u16> {
    data.chunks(2)
        .map(|c| u16::from_le_bytes([c[0], *c.get(1).unwrap_or(&0xFF)]))
        .collect()
}

/// Flash words as file bytes (little-endian).
pub fn words_to_bytes(words: &[u16]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_layout() {
        let c = command(op::PROGRAM, 0x1F_FFFF, 0xBEEF);
        let mut b = [0u8; 8];
        b[..6].copy_from_slice(&c);
        let v = u64::from_le_bytes(b);
        assert_eq!(v & 0xF, 4);
        assert_eq!((v >> 4) & 0xFF_FFFF, 0x1F_FFFF);
        assert_eq!((v >> 28) & 0xFFFF, 0xBEEF);
    }

    #[test]
    fn status_layout() {
        let v: u64 = (0x4E52u64 << 32) | (1 << 16) | 0x1234;
        let s = status(&v.to_le_bytes()[..6]);
        assert_eq!(s.magic, MAGIC);
        assert!(s.ready && !s.busy);
        assert_eq!(s.data, 0x1234);
    }

    #[test]
    fn byte_order() {
        assert_eq!(bytes_to_words(&[0x34, 0x12, 0x56]), vec![0x1234, 0xFF56]);
        assert_eq!(words_to_bytes(&[0x1234]), vec![0x34, 0x12]);
    }
}
