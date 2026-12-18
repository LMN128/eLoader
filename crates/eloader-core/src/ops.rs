// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! High level operations shared by the CLI and the GUI.

use std::time::{Duration, Instant};

use eloader_jtag::Jtag;

use crate::bitfile::{Bitstream, normalize_part};
use crate::detect::{DetectedBoard, detect_boards};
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

use std::sync::atomic::{AtomicBool, Ordering};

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

/// How many times an operation is started in total when the USB connection breaks.
const USB_ATTEMPTS: usize = 3;
/// How long to wait for a board to come back after a USB reset.
const RECONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Run `f`; when the USB connection breaks (FT_IO_ERROR), wait until the board has
/// re-enumerated (the D2XX port issues FT_CyclePort when it is closed) and start over.
fn with_usb_recovery<T>(
    board: &DetectedBoard,
    job: &mut Job,
    mut f: impl FnMut(&DetectedBoard, &mut Job) -> Result<T>,
) -> Result<T> {
    let mut current = board.clone();
    let mut attempt = 1;
    loop {
        match f(&current, job) {
            Err(e) if e.is_usb_lost() && attempt < USB_ATTEMPTS => {
                (job.log)(format!(
                    "USB connection lost ({e}), reconnecting the board..."
                ));
                for note in eloader_ftdi::d2xx::take_recovery_notes() {
                    (job.log)(format!("  {note}"));
                }
                current = match wait_for_board(&current, job) {
                    Ok(b) => b,
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(_) => {
                        return Err(Error::Other(format!(
                            "{e}; the board did not reconnect - unplug and replug it"
                        )));
                    }
                };
                attempt += 1;
                (job.log)(format!(
                    "Board reconnected, starting again (attempt {attempt}/{USB_ATTEMPTS})..."
                ));
            }
            result => return result,
        }
    }
}

/// Wait until a board with the same serial number and description can be opened again.
/// Every state change is logged, so a failed recovery shows what the driver reported.
fn wait_for_board(board: &DetectedBoard, job: &mut Job) -> Result<DetectedBoard> {
    // Give the device time to drop off the bus before looking for it again.
    const SETTLE: Duration = Duration::from_millis(1500);
    std::thread::sleep(SETTLE);
    let start = Instant::now();
    let mut last_state = String::new();
    let mut note = |job: &mut Job, state: String| {
        if state != last_state {
            (job.log)(format!(
                "  {:.1} s: {state}",
                (start.elapsed() + SETTLE).as_secs_f64()
            ));
            last_state = state;
        }
    };
    while start.elapsed() < RECONNECT_TIMEOUT {
        if job.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let found = match detect_boards(false) {
            Err(e) => {
                note(job, format!("device list failed: {e}"));
                None
            }
            Ok(boards) => boards
                .into_iter()
                .find(|b| b.serial == board.serial && b.description == board.description),
        };
        match found {
            None => note(job, "board not on the USB bus".into()),
            Some(b) => {
                let presence = if b.in_use {
                    "board present, still marked as open"
                } else {
                    "board present"
                };
                // A stale "open" flag is ignored after a few seconds: try to open it anyway.
                if !b.in_use || start.elapsed() > Duration::from_secs(5) {
                    // Let the driver finish setting up the re-enumerated device.
                    std::thread::sleep(Duration::from_millis(500));
                    match open_jtag(&b, 1_000_000) {
                        Ok(_) => return Ok(b),
                        Err(e) => note(job, format!("{presence}, cannot open it: {e}")),
                    }
                } else {
                    note(job, presence.into());
                }
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err(Error::Other("timeout".into()))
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
    with_usb_recovery(board, job, |b, job| {
        program_flash_once(b, data, options, job)
    })
}

fn program_flash_once(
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
    with_usb_recovery(board, job, |b, job| verify_flash_once(b, data, job))
}

fn verify_flash_once(board: &DetectedBoard, data: &[u8], job: &mut Job) -> Result<()> {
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
    with_usb_recovery(board, job, erase_flash_once)
}

fn erase_flash_once(board: &DetectedBoard, job: &mut Job) -> Result<()> {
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
    with_usb_recovery(board, job, |b, job| read_flash_once(b, len, job))
}

fn read_flash_once(board: &DetectedBoard, len: Option<usize>, job: &mut Job) -> Result<Vec<u8>> {
    let (mut bridge, flash) = open_bridge(board, job)?;
    let len = len.unwrap_or(flash.size).min(flash.size);
    (job.log)(format!("Reading {len} bytes..."));
    let data = bridge.read(len, Phase::Read, &mut *job.progress, job.cancel)?;
    finish(bridge, job)?;
    Ok(data)
}

// ---------------------------------------------------------------- parallel NOR flash (RetroCoreX)

fn check_nor_board(board: &DetectedBoard) -> Result<()> {
    match board.board {
        Some(b) if b.nor_flash => Ok(()),
        _ => Err(Error::Other(
            "this board has no parallel flash (RetroCoreX only)".into(),
        )),
    }
}

/// Read the whole parallel NOR flash (RetroCoreX FLASH1) as little-endian words.
pub fn read_nor(board: &DetectedBoard, job: &mut Job) -> Result<Vec<u8>> {
    check_nor_board(board)?;
    with_usb_recovery(board, job, read_nor_once)
}

fn read_nor_once(board: &DetectedBoard, job: &mut Job) -> Result<Vec<u8>> {
    let (mut bridge, _) = open_bridge(board, job)?;
    let words = {
        let mut nor = crate::nor::Nor::open(&mut bridge)?;
        let info = nor.identify()?;
        (job.log)(format!("Parallel flash: {}", info.describe()));
        (job.log)(format!("Reading {} bytes...", info.bytes()));
        nor.read(0, info.words, Phase::Read, &mut *job.progress, job.cancel)?
    };
    finish(bridge, job)?;
    Ok(crate::nor::words_to_bytes(&words))
}

/// Erase, program and optionally verify the parallel NOR flash (RetroCoreX FLASH1).
pub fn write_nor(board: &DetectedBoard, data: &[u8], verify: bool, job: &mut Job) -> Result<()> {
    check_nor_board(board)?;
    with_usb_recovery(board, job, |b, job| write_nor_once(b, data, verify, job))
}

fn write_nor_once(board: &DetectedBoard, data: &[u8], verify: bool, job: &mut Job) -> Result<()> {
    let (mut bridge, _) = open_bridge(board, job)?;
    {
        let mut nor = crate::nor::Nor::open(&mut bridge)?;
        let info = nor.identify()?;
        (job.log)(format!("Parallel flash: {}", info.describe()));
        if data.len() > info.bytes() {
            return Err(Error::Other(format!(
                "file ({} bytes) is larger than the parallel flash ({} bytes)",
                data.len(),
                info.bytes()
            )));
        }
        let words = crate::nor::bytes_to_words(data);
        if words.len() * 2 > info.bytes() / 2 {
            (job.log)("Erasing the whole parallel flash...".into());
            (job.progress)(Phase::Erase, 0, 1);
            nor.erase_chip()?;
            (job.progress)(Phase::Erase, 1, 1);
        } else {
            (job.log)(format!("Erasing {} kB...", words.len().div_ceil(2048) * 4));
            nor.erase_sectors(words.len(), &mut *job.progress, job.cancel)?;
        }
        (job.log)(format!("Writing {} bytes...", data.len()));
        nor.program(&words, &mut *job.progress, job.cancel)?;
        if verify {
            (job.log)("Verifying...".into());
            let read = crate::nor::words_to_bytes(&nor.read(
                0,
                words.len(),
                Phase::Verify,
                &mut *job.progress,
                job.cancel,
            )?);
            if let Some(i) = read.iter().zip(data).position(|(a, b)| a != b) {
                return Err(Error::VerifyFailed {
                    address: i,
                    expected: data[i],
                    read: read[i],
                });
            }
            (job.log)("Verify OK.".into());
        }
    }
    finish(bridge, job)
}
