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
    pub const CFG_IN: u8 = 0x05;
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
    Ok(())
}
