// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! Xilinx 7-series helpers.

use std::time::{Duration, Instant};

use eloader_jtag::Jtag;

use crate::{Error, Result};

/// The upper 4 bits of an IDCODE are the silicon revision and are ignored.
pub const IDCODE_MASK: u32 = 0x0FFF_FFFF;

/// Known 7-series IDCODEs (revision bits cleared). Used for display only.
const PARTS: &[(u32, &str)] = &[
    (0x0362_E093, "xc7a15t"),
    (0x0362_D093, "xc7a35t"),
    (0x0362_C093, "xc7a50t"),
    (0x0363_2093, "xc7a75t"),
    (0x0363_1093, "xc7a100t"),
    (0x0363_6093, "xc7a200t"),
    (0x0362_2093, "xc7s6"),
    (0x0362_0093, "xc7s15"),
    (0x037C_4093, "xc7s25"),
    (0x0362_F093, "xc7s50"),
    (0x037C_8093, "xc7s75"),
    (0x037C_7093, "xc7s100"),
];

/// Part name for an IDCODE, or `"unknown"`.
pub fn part_name(idcode: u32) -> &'static str {
    let id = idcode & IDCODE_MASK;
    PARTS
        .iter()
        .find(|(c, _)| *c == id)
        .map(|(_, n)| *n)
        .unwrap_or("unknown")
}

/// True when two IDCODEs refer to the same part.
pub fn idcode_matches(a: u32, b: u32) -> bool {
    a & IDCODE_MASK == b & IDCODE_MASK
}

/// Silicon revision of an IDCODE.
pub fn revision(idcode: u32) -> u8 {
    (idcode >> 28) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp() {
        // 2026-12-01 17:11:20 -> day 1, month 12, year 26, 17:11:20
        let v = (1 << 27) | (12 << 23) | (26 << 17) | (17 << 12) | (11 << 6) | 20;
        assert_eq!(decode_timestamp(v).as_deref(), Some("2026-12-01 17:11:20"));
        assert_eq!(decode_timestamp(0xFFFF_FFFF), None);
        assert_eq!(decode_timestamp(0), None);
    }

    #[test]
    fn config_word_order() {
        // Sync word AA995566 -> bytes AA 99 55 66, bit-reversed: 55 99 AA 66.
        assert_eq!(config_words(&[0xAA99_5566]), vec![0x55, 0x99, 0xAA, 0x66]);
    }

    #[test]
    fn names() {
        assert_eq!(part_name(0x1363_1093), "xc7a100t");
        assert_eq!(part_name(0x0362_D093), "xc7a35t");
        assert!(idcode_matches(0x1363_1093, 0x0363_1093));
        assert_eq!(revision(0x1363_1093), 1);
    }
}

/// 7-series JTAG instructions (IR length 6), UG470 table 6-3.
pub mod instr {
    pub const USER1: u8 = 0x02;
    pub const USER2: u8 = 0x03;
    pub const CFG_OUT: u8 = 0x04;
    pub const CFG_IN: u8 = 0x05;
    pub const USERCODE: u8 = 0x08;
    pub const IDCODE: u8 = 0x09;
    pub const JPROGRAM: u8 = 0x0B;
    pub const JSTART: u8 = 0x0C;
    pub const ISC_NOOP: u8 = 0x14;
    pub const BYPASS: u8 = 0x3F;
}

/// Instruction register length of a single 7-series device.
pub const IR_LEN: usize = 6;

/// IR capture bits (UG470): bit 4 = INIT complete, bit 5 = DONE.
pub const IR_CAPTURE_INIT: u8 = 0x10;
pub const IR_CAPTURE_DONE: u8 = 0x20;

/// Load an instruction and return the captured IR status bits.
pub fn instruction(jtag: &mut Jtag, code: u8) -> Result<u8> {
    Ok(jtag.shift_ir_read(IR_LEN, &[code])?[0] & 0x3F)
}

/// Reverse the bit order of every byte (configuration data is MSB first, JTAG shifts LSB first).
pub fn bit_reverse(data: &[u8]) -> Vec<u8> {
    data.iter().map(|b| b.reverse_bits()).collect()
}

/// Program the FPGA configuration memory (volatile) over JTAG – UG470, "JTAG configuration".
///
/// `progress` receives the number of bytes sent.
pub fn program_ram(
    jtag: &mut Jtag,
    bitstream: &[u8],
    mut progress: impl FnMut(usize),
) -> Result<()> {
    jtag.reset()?;
    jtag.goto(eloader_jtag::State::RunTestIdle)?;

    // Clear the configuration memory and wait for INIT.
    instruction(jtag, instr::JPROGRAM)?;
    let start = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(20));
        let status = instruction(jtag, instr::ISC_NOOP)?;
        if status & IR_CAPTURE_INIT != 0 {
            break;
        }
        if start.elapsed() > Duration::from_secs(2) {
            return Err(Error::Other(format!(
                "FPGA did not finish clearing its configuration (IR capture {status:02X})"
            )));
        }
    }
    jtag.idle_clocks(10_000)?;

    // Shift the bitstream into CFG_IN.
    instruction(jtag, instr::CFG_IN)?;
    let data = bit_reverse(bitstream);
    jtag.shift_dr(data.len() * 8, &data, &mut progress)?;

    // Start-up sequence.
    jtag.idle_clocks(10_000)?;
    instruction(jtag, instr::JSTART)?;
    jtag.idle_clocks(2_000)?;
    let status = instruction(jtag, instr::BYPASS)?;
    jtag.reset()?;
    if status & IR_CAPTURE_DONE == 0 {
        return Err(Error::Other(format!(
            "configuration failed: DONE not asserted (IR capture {status:02X})"
        )));
    }
    Ok(())
}

/// Reboot the FPGA from its configuration flash (JPROGRAM).
pub fn reboot(jtag: &mut Jtag) -> Result<()> {
    jtag.reset()?;
    instruction(jtag, instr::JPROGRAM)?;
    jtag.reset()?;
    jtag.flush()?;
    Ok(())
}

// ------------------------------------------------------------------ register readback

/// Configuration registers (UG470, table 5-23).
pub mod reg {
    pub const STAT: u8 = 0x07;
    pub const AXSS: u8 = 0x0D; // USR_ACCESS
    pub const BOOTSTS: u8 = 0x16;
}

/// STAT register: DONE bit.
pub const STAT_DONE: u32 = 1 << 14;

/// Information about the design currently running in the FPGA, read without disturbing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct DesignInfo {
    /// FPGA is configured (DONE).
    pub done: bool,
    /// JTAG USERCODE (BITSTREAM.CONFIG.USERID), 0xFFFFFFFF when not set.
    pub usercode: u32,
    /// USR_ACCESS register (BITSTREAM.CONFIG.USR_ACCESS, e.g. TIMESTAMP).
    pub usr_access: u32,
    pub stat: u32,
    pub bootsts: u32,
}

impl DesignInfo {
    /// Decode USR_ACCESS as a Vivado TIMESTAMP: "2026-12-01 17:11:20".
    pub fn timestamp(&self) -> Option<String> {
        decode_timestamp(self.usr_access)
    }

    /// Short boot status text from BOOTSTS (status of the last configuration).
    pub fn boot_status(&self) -> String {
        let b = self.bootsts & 0xFF;
        let mut flags = Vec::new();
        if b & (1 << 5) != 0 {
            flags.push("CRC error");
        }
        if b & (1 << 4) != 0 {
            flags.push("ID error");
        }
        if b & (1 << 3) != 0 {
            flags.push("watchdog timeout");
        }
        if b & (1 << 1) != 0 {
            flags.push("fallback");
        }
        if flags.is_empty() {
            "OK".into()
        } else {
            flags.join(", ")
        }
    }
}

/// Vivado USR_ACCESS TIMESTAMP layout (UG908): day[31:27] month[26:23] year-2000[22:17]
/// hour[16:12] minute[11:6] second[5:0].
pub fn decode_timestamp(v: u32) -> Option<String> {
    let day = v >> 27;
    let month = (v >> 23) & 0xF;
    let year = 2000 + ((v >> 17) & 0x3F);
    let hour = (v >> 12) & 0x1F;
    let minute = (v >> 6) & 0x3F;
    let second = v & 0x3F;
    let valid = (1..=31).contains(&day)
        && (1..=12).contains(&month)
        && hour < 24
        && minute < 60
        && second < 60;
    (valid && v != 0xFFFF_FFFF)
        .then(|| format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"))
}

/// Configuration words as JTAG data (MSB first per word, bit-reversed per byte).
fn config_words(words: &[u32]) -> Vec<u8> {
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
    bit_reverse(&bytes)
}

/// Read one configuration register over JTAG (UG470 "Reading configuration registers").
/// Non-destructive: the running design keeps running.
pub fn read_register(jtag: &mut Jtag, register: u8) -> Result<u32> {
    const SYNC: u32 = 0xAA99_5566;
    const NOOP: u32 = 0x2000_0000;
    let read_header = 0x2800_0001 | ((register as u32) << 13);
    jtag.reset()?;
    instruction(jtag, instr::CFG_IN)?;
    let words = config_words(&[0xFFFF_FFFF, SYNC, NOOP, read_header, NOOP, NOOP]);
    jtag.shift_dr(words.len() * 8, &words, |_| {})?;
    instruction(jtag, instr::CFG_OUT)?;
    let out = jtag.shift_dr_read(32, &[0; 4])?;
    let value = u32::from_le_bytes([out[0], out[1], out[2], out[3]]).reverse_bits();
    // Desynchronise the configuration logic again.
    instruction(jtag, instr::CFG_IN)?;
    let words = config_words(&[0x3000_8001, 0x0000_000D, NOOP, NOOP]);
    jtag.shift_dr(words.len() * 8, &words, |_| {})?;
    jtag.reset()?;
    Ok(value)
}

/// Read USERCODE, USR_ACCESS, STAT and BOOTSTS of the running design.
pub fn read_design_info(jtag: &mut Jtag) -> Result<DesignInfo> {
    jtag.reset()?;
    instruction(jtag, instr::USERCODE)?;
    let uc = jtag.shift_dr_read(32, &[0xFF; 4])?;
    let usercode = u32::from_le_bytes([uc[0], uc[1], uc[2], uc[3]]);
    let stat = read_register(jtag, reg::STAT)?;
    let usr_access = read_register(jtag, reg::AXSS)?;
    let bootsts = read_register(jtag, reg::BOOTSTS)?;
    Ok(DesignInfo {
        done: stat & STAT_DONE != 0,
        usercode,
        usr_access,
        stat,
        bootsts,
    })
}
