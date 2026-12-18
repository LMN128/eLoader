// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! High level operations shared by the CLI and the GUI.

use eloader_jtag::Jtag;

use crate::bitfile::{Bitstream, normalize_part};
use crate::detect::DetectedBoard;
use crate::xilinx;
use crate::{Error, Result};

/// Result of the pre-operation identity check.
#[derive(Debug, Clone, Copy)]
pub struct Identity {
    pub idcode: u32,
    pub part: &'static str,
}

/// Read the IDCODE and compare it with the expected board (SPEC 2.2, step 2).
pub fn check_idcode(jtag: &mut Jtag, board: &DetectedBoard) -> Result<Identity> {
    let idcode = jtag.read_idcode()?;
    if idcode == 0 || idcode == 0xFFFF_FFFF {
        return Err(Error::Other(format!(
            "no JTAG device responded (IDCODE {idcode:08X})"
        )));
    }
    let part = xilinx::part_name(idcode);
    if let Some(expected) = board.board
        && !xilinx::idcode_matches(idcode, expected.idcode)
    {
        return Err(Error::IdcodeMismatch {
            expected: expected.idcode,
            expected_part: xilinx::part_name(expected.idcode),
            read: idcode,
            read_part: part,
        });
    }
    Ok(Identity { idcode, part })
}

/// Compare the `.bit` header part with the board (SPEC 2.2, step 4).
pub fn check_bitstream_part(
    bitstream: &Bitstream,
    board: &DetectedBoard,
    identity: Identity,
) -> Result<()> {
    let Some(header) = &bitstream.header else {
        return Ok(());
    };
    let ok = match board.board {
        Some(b) => bitstream.part_matches(b.fpga).unwrap_or(true),
        // Unknown board: at least the device must match the IDCODE.
        None => normalize_part(&header.part).starts_with(&normalize_part(identity.part)),
    };
    if ok {
        Ok(())
    } else {
        Err(Error::PartMismatch {
            file: header.part.clone(),
            board: board
                .board
                .map(|b| b.fpga)
                .unwrap_or(identity.part)
                .to_string(),
        })
    }
}

// ------------------------------------------------------------------ flash operations

use std::sync::atomic::AtomicBool;

use crate::detect::open_jtag;
use crate::flash::{Bridge, FlashInfo, Phase};

/// Callbacks of a flash job.
pub struct Job<'a> {
    pub log: &'a mut dyn FnMut(String),
    pub progress: &'a mut dyn FnMut(Phase, usize, usize),
    pub cancel: &'a AtomicBool,
    /// Upper limit of the JTAG clock (Hz), see [`crate::flash::DEFAULT_MAX_FREQ_HZ`].
    pub max_freq_hz: u32,
}

/// Open JTAG, check the IDCODE, load the bridge and identify the flash.
fn open_bridge(board: &DetectedBoard, job: &mut Job) -> Result<(Bridge, FlashInfo)> {
    let mut jtag = open_jtag(board, 1_000_000)?;
    let identity = check_idcode(&mut jtag, board)?;
    (job.log)(format!(
        "IDCODE {:08X} ({})",
        identity.idcode, identity.part
    ));
    (job.log)(format!(
        "Loading flash bridge (JTAG up to {} MHz)...",
        job.max_freq_hz as f64 / 1e6
    ));
    let mut bridge = Bridge::open(board, jtag, job.max_freq_hz, &mut *job.progress)?;
    let flash = bridge.identify()?;
    (job.log)(format!("Flash: {}", flash.describe()));
    Ok((bridge, flash))
}

fn finish(bridge: Bridge, job: &mut Job) -> Result<()> {
    (job.log)("Rebooting FPGA from flash...".into());
    if bridge.reboot()? {
        (job.log)("FPGA configured from flash (DONE).".into());
    } else {
        (job.log)("Warning: DONE not asserted after reboot from flash.".into());
    }
    Ok(())
}

/// Options for [`program_flash`].
#[derive(Debug, Clone, Copy, Default)]
pub struct FlashOptions {
    /// Read back and compare after programming.
    pub verify: bool,
    /// Erase the whole chip (Chip Erase) instead of only the range of the bitstream.
    /// Faster on SST26, but destroys any user data stored after the bitstream.
    pub erase_all: bool,
}

/// Erase, program `data`, optionally verify, reboot the FPGA.
pub fn program_flash(
    board: &DetectedBoard,
    data: &[u8],
    options: FlashOptions,
    job: &mut Job,
) -> Result<()> {
    let (mut bridge, flash) = open_bridge(board, job)?;
    if data.len() > flash.size {
        return Err(Error::Other(format!(
            "bitstream ({} bytes) is larger than the flash ({} bytes)",
            data.len(),
            flash.size
        )));
    }
    bridge.unlock(&flash)?;
    if options.erase_all {
        (job.log)("Erasing the whole flash...".into());
        bridge.erase_chip(&mut *job.progress)?;
    } else {
        (job.log)(format!("Erasing {} kB...", data.len().div_ceil(4096) * 4));
        bridge.erase_range(&flash, data.len(), &mut *job.progress, job.cancel)?;
    }
    (job.log)(format!("Writing {} bytes...", data.len()));
    bridge.program(&flash, data, &mut *job.progress, job.cancel)?;
    if options.verify {
        (job.log)("Verifying...".into());
        bridge.verify(data, &mut *job.progress, job.cancel)?;
        (job.log)("Verify OK.".into());
    }
    finish(bridge, job)
}

/// Compare the flash content with `data`.
pub fn verify_flash(board: &DetectedBoard, data: &[u8], job: &mut Job) -> Result<()> {
    let (mut bridge, _) = open_bridge(board, job)?;
    (job.log)("Verifying...".into());
    let result = bridge.verify(data, &mut *job.progress, job.cancel);
    finish(bridge, job)?;
    result?;
    (job.log)("Verify OK.".into());
    Ok(())
}

/// Erase the whole flash.
pub fn erase_flash(board: &DetectedBoard, job: &mut Job) -> Result<()> {
    let (mut bridge, flash) = open_bridge(board, job)?;
    bridge.unlock(&flash)?;
    (job.log)("Erasing the whole flash (may take a while)...".into());
    bridge.erase_chip(&mut *job.progress)?;
    (job.log)("Flash erased.".into());
    // The FPGA stays unconfigured after a reboot from an empty flash.
    let _ = bridge.reboot()?;
    Ok(())
}

/// Read `len` bytes (or the whole flash when `None`).
pub fn read_flash(board: &DetectedBoard, len: Option<usize>, job: &mut Job) -> Result<Vec<u8>> {
    let (mut bridge, flash) = open_bridge(board, job)?;
    let len = len.unwrap_or(flash.size).min(flash.size);
    (job.log)(format!("Reading {len} bytes..."));
    let data = bridge.read(len, Phase::Read, &mut *job.progress, job.cancel)?;
    finish(bridge, job)?;
    Ok(data)
}
