// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! eLeMeNt Loader command line interface.

use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::time::Instant;

use eloader_core::bitfile::Bitstream;
use eloader_core::{DetectedBoard, Error, detect_boards, open_jtag, ops, select, xilinx};
use eloader_ftdi::d2xx::D2xx;

mod gui;
mod settings;
mod theme;

const VERSION: &str = env!("ELOADER_VERSION");

/// JTAG clock limit for flash commands (`--speed`).
static FLASH_MAX_HZ: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(eloader_core::flash::DEFAULT_MAX_FREQ_HZ);

/// eLeMeNt Loader - load bitstreams into eLeMeNt and Alchitry boards.
#[derive(Parser)]
#[command(name = "eloader", version = VERSION, about, long_about = None)]
struct Cli {
    /// USB access method: d2xx (FTDI driver, default on Windows) or usb (direct, default on Linux / macOS).
    #[arg(long, global = true, value_parser = ["d2xx", "usb"])]
    backend: Option<String>,
    /// Maximum JTAG clock in MHz for flash commands (flash, verify, erase, read).
    /// Lower it if programming fails with USB errors.
    #[arg(long, global = true, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..=30))]
    speed: u32,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Print the Linux udev rule that gives users access to the boards.
    Udev,
    /// List connected boards.
    List {
        /// Machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Show board details and read the FPGA IDCODE over JTAG.
    Info {
        /// Board index or serial number.
        #[arg(short, long, default_value = "0")]
        device: String,
        /// JTAG clock in Hz.
        #[arg(long, default_value_t = 1_000_000)]
        freq: u32,
    },
    /// Program the FPGA RAM (volatile) with a .bit or .bin file.
    Ram {
        /// Bitstream file (.bit or .bin).
        file: PathBuf,
        /// Board index or serial number.
        #[arg(short, long, default_value = "0")]
        device: String,
        /// JTAG clock in Hz.
        #[arg(long, default_value_t = 30_000_000)]
        freq: u32,
        /// Ignore a part mismatch in the .bit header (the IDCODE is always checked).
        #[arg(long)]
        force: bool,
    },
    /// Program the configuration flash (persistent) with a .bit or .bin file.
    Flash {
        /// Bitstream file (.bit or .bin).
        file: PathBuf,
        /// Board index or serial number.
        #[arg(short, long, default_value = "0")]
        device: String,
        /// Skip the read-back verification.
        #[arg(long)]
        no_verify: bool,
        /// Erase the whole flash first (Chip Erase) - destroys data stored after the bitstream.
        #[arg(long)]
        erase_all: bool,
        /// Ignore a part mismatch in the .bit header (the IDCODE is always checked).
        #[arg(long)]
        force: bool,
    },
    /// Compare the flash content with a .bit or .bin file.
    Verify {
        /// Bitstream file (.bit or .bin).
        file: PathBuf,
        /// Board index or serial number.
        #[arg(short, long, default_value = "0")]
        device: String,
    },
    /// Erase the whole configuration flash.
    Erase {
        /// Board index or serial number.
        #[arg(short, long, default_value = "0")]
        device: String,
    },
    /// Read or write the parallel flash of a RetroCoreX (FLASH1).
    Nor {
        #[command(subcommand)]
        action: NorAction,
    },
    /// Read the flash into a file.
    Read {
        /// Output file.
        file: PathBuf,
        /// Number of bytes (default: whole flash).
        #[arg(long)]
        size: Option<usize>,
        /// Board index or serial number.
        #[arg(short, long, default_value = "0")]
        device: String,
    },
}

/// Exit codes (docs/SPEC.md, 4.1).
mod exit {
    pub const ERROR: u8 = 1;
    pub const NOT_FOUND: u8 = 2;
    pub const MISMATCH: u8 = 3;
    pub const VERIFY: u8 = 4;
    pub const CANCELLED: u8 = 5;
}

#[derive(Subcommand)]
enum NorAction {
    /// Read the whole parallel flash into a file (little-endian words).
    Read {
        /// Output file.
        file: PathBuf,
        /// Board index or serial number.
        #[arg(short, long, default_value = "0")]
        device: String,
    },
    /// Erase the parallel flash and write a file into it (little-endian words).
    Write {
        /// Input file.
        file: PathBuf,
        /// Board index or serial number.
        #[arg(short, long, default_value = "0")]
        device: String,
        /// Skip the read-back verification.
        #[arg(long)]
        no_verify: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    FLASH_MAX_HZ.store(cli.speed * 1_000_000, std::sync::atomic::Ordering::Relaxed);
    match cli.backend.as_deref() {
        Some("d2xx") => eloader_core::Backend::set(eloader_core::Backend::D2xx),
        Some("usb") => eloader_core::Backend::set(eloader_core::Backend::Usb),
        _ => {}
    }
    let result = match cli.command {
        None => {
            hide_console_if_owned();
            gui::run()
        }
        Some(Command::List { json }) => cmd_list(json),
        Some(Command::Info { device, freq }) => cmd_info(&device, freq),
        Some(Command::Ram {
            file,
            device,
            freq,
            force,
        }) => cmd_ram(&file, &device, freq, force),
        Some(Command::Flash {
            file,
            device,
            no_verify,
            erase_all,
            force,
        }) => cmd_flash(
            &file,
            &device,
            ops::FlashOptions {
                verify: !no_verify,
                erase_all,
            },
            force,
        ),
        Some(Command::Verify { file, device }) => cmd_verify(&file, &device),
        Some(Command::Erase { device }) => cmd_erase(&device),
        Some(Command::Read { file, size, device }) => cmd_read(&file, size, &device),
        Some(Command::Nor { action }) => match action {
            NorAction::Read { file, device } => cmd_nor_read(&file, &device),
            NorAction::Write {
                file,
                device,
                no_verify,
            } => cmd_nor_write(&file, &device, !no_verify),
        },
        Some(Command::Udev) => {
            print!("{}", eloader_ftdi::usb::UDEV_RULE);
            eprintln!();
            eprintln!("Install (Linux):");
            eprintln!("  eloader udev | sudo tee /etc/udev/rules.d/99-eloader.rules");
            eprintln!("  sudo udevadm control --reload-rules && sudo udevadm trigger");
            eprintln!("Then unplug and replug the board.");
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:#}");
            let code = match e.downcast_ref::<Error>() {
                Some(Error::NoBoard | Error::BoardNotFound(_)) => exit::NOT_FOUND,
                Some(Error::IdcodeMismatch { .. } | Error::PartMismatch { .. }) => exit::MISMATCH,
                Some(Error::VerifyFailed { .. }) => exit::VERIFY,
                Some(Error::Cancelled) => exit::CANCELLED,
                _ => exit::ERROR,
            };
            ExitCode::from(code)
        }
    }
}

fn print_board(b: &DetectedBoard) {
    println!(
        "[{}] {}",
        b.index,
        b.manufacturer
            .as_deref()
            .unwrap_or("(manufacturer unavailable)")
    );
    println!("        {}", b.description);
    println!(
        "            {}",
        if b.serial.is_empty() {
            "(no serial number)"
        } else {
            &b.serial
        }
    );
    let mut status = format!("        Board: {}", b.board_name());
    if let Some(board) = b.board {
        status.push_str(&format!(" ({})", board.fpga));
    }
    status.push_str(&format!("  [{}]", b.backend));
    if b.in_use {
        status.push_str("  [in use by another application]");
    }
    println!("{status}");
}

fn cmd_list(json: bool) -> Result<()> {
    let boards = detect_boards(true)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&boards)?);
        return Ok(());
    }
    if boards.is_empty() {
        println!("No boards found.");
        return Ok(());
    }
    for (i, b) in boards.iter().enumerate() {
        if i > 0 {
            println!();
        }
        print_board(b);
    }
    Ok(())
}

fn cmd_info(device: &str, freq: u32) -> Result<()> {
    let d2xx = D2xx::get()?;
    println!(
        "D2XX library: {} (version {})",
        d2xx.path(),
        d2xx.library_version().unwrap_or_else(|| "unknown".into())
    );
    let boards = detect_boards(true)?;
    let board = select(&boards, device)?;
    print_board(board);

    let mut jtag = open_jtag(board, freq).context("cannot open JTAG channel")?;
    let idcode = jtag.read_idcode().context("cannot read IDCODE")?;
    println!(
        "        JTAG clock: {:.3} MHz",
        jtag.frequency() as f64 / 1e6
    );
    println!(
        "        IDCODE: {idcode:08X} ({}, revision {})",
        xilinx::part_name(idcode),
        xilinx::revision(idcode)
    );
    if idcode == 0 || idcode == 0xFFFF_FFFF {
        anyhow::bail!("no JTAG device responded (IDCODE {idcode:08X})");
    }
    match xilinx::read_design_info(&mut jtag) {
        Ok(d) if !d.done => println!("        Design: FPGA not configured"),
        Ok(d) => {
            match d.timestamp() {
                Some(t) => println!(
                    "        Design: built {t} (USR_ACCESS {:08X})",
                    d.usr_access
                ),
                None => println!("        Design: USR_ACCESS {:08X}", d.usr_access),
            }
            println!("        USERCODE: {:08X}", d.usercode);
            println!(
                "        Boot status: {} (BOOTSTS {:08X}, STAT {:08X})",
                d.boot_status(),
                d.bootsts,
                d.stat
            );
        }
        Err(e) => println!("        Design: cannot read configuration registers ({e})"),
    }
    if let Some(expected) = board.board {
        if xilinx::idcode_matches(idcode, expected.idcode) {
            println!("        IDCODE matches {}.", expected.name);
        } else {
            return Err(Error::IdcodeMismatch {
                expected: expected.idcode,
                expected_part: xilinx::part_name(expected.idcode),
                read: idcode,
                read_part: xilinx::part_name(idcode),
            }
            .into());
        }
    }
    Ok(())
}

fn print_bitstream(path: &std::path::Path, b: &Bitstream) {
    println!(
        "File: {} ({} bytes of configuration data)",
        path.display(),
        b.data.len()
    );
    if let Some(h) = &b.header {
        println!("      design {}", h.design);
        println!("      part   {}", h.part);
        println!("      built  {} {}", h.date, h.time);
    }
    if let Some(t) = b.usr_access().and_then(xilinx::decode_timestamp) {
        println!("      USR_ACCESS timestamp {t}");
    }
}

fn progress_bar(len: u64, label: &str) -> indicatif::ProgressBar {
    let pb = indicatif::ProgressBar::new(len);
    pb.set_style(
        indicatif::ProgressStyle::with_template(
            "{msg:10} [{bar:40}] {percent:>3}% {bytes}/{total_bytes} {bytes_per_sec}",
        )
        .unwrap()
        .progress_chars("=> "),
    );
    pb.set_message(label.to_string());
    pb
}

fn cmd_ram(file: &std::path::Path, device: &str, freq: u32, force: bool) -> Result<()> {
    let bitstream = Bitstream::load(file)?;
    print_bitstream(file, &bitstream);

    let boards = detect_boards(true)?;
    let board = select(&boards, device)?;
    print_board(board);

    let mut jtag = open_jtag(board, freq).context("cannot open JTAG channel")?;
    let identity = ops::check_idcode(&mut jtag, board)?;
    println!("        IDCODE {:08X} ({})", identity.idcode, identity.part);
    if let Err(e) = ops::check_bitstream_part(&bitstream, board, identity) {
        if force {
            println!("Warning: {e}");
        } else {
            return Err(e.into());
        }
    }

    let start = Instant::now();
    let pb = progress_bar(bitstream.data.len() as u64, "RAM");
    let result = xilinx::program_ram(&mut jtag, &bitstream.data, |n| pb.set_position(n as u64));
    pb.finish_and_clear();
    result?;
    println!(
        "FPGA configured (DONE) in {:.1} s at {:.1} MHz JTAG.",
        start.elapsed().as_secs_f64(),
        jtag.frequency() as f64 / 1e6
    );
    Ok(())
}

/// When started by double-click, Windows creates a console just for us: hide it for the GUI.
/// When started from cmd / PowerShell the console is shared and stays.
fn hide_console_if_owned() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
            fn FreeConsole() -> i32;
        }
        let mut pids = [0u32; 4];
        let count = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) };
        if count == 1 {
            unsafe { FreeConsole() };
        }
    }
}

// ------------------------------------------------------------------ flash commands

/// Load a bitstream, select the board and check the .bit part.
fn prepare(
    file: &std::path::Path,
    device: &str,
    force: bool,
) -> Result<(Bitstream, DetectedBoard)> {
    let bitstream = Bitstream::load(file)?;
    print_bitstream(file, &bitstream);
    let board = select_board(device)?;
    if let (Some(h), Some(b)) = (&bitstream.header, board.board)
        && bitstream.part_matches(b.fpga) == Some(false)
    {
        let e = Error::PartMismatch {
            file: h.part.clone(),
            board: b.fpga.to_string(),
        };
        if force {
            println!("Warning: {e}");
        } else {
            return Err(e.into());
        }
    }
    Ok((bitstream, board))
}

fn select_board(device: &str) -> Result<DetectedBoard> {
    let boards = detect_boards(true)?;
    let board = select(&boards, device)?.clone();
    print_board(&board);
    Ok(board)
}

/// Run a flash job with a progress bar per phase.
fn run_job<T>(f: impl FnOnce(&mut ops::Job) -> eloader_core::Result<T>) -> Result<T> {
    use eloader_core::flash::Phase;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let bar: std::cell::RefCell<Option<(Phase, indicatif::ProgressBar)>> =
        std::cell::RefCell::new(None);
    let mut log = |line: String| {
        if let Some((_, pb)) = bar.borrow().as_ref() {
            pb.suspend(|| println!("{line}"));
        } else {
            println!("{line}");
        }
    };
    let mut progress = |phase: Phase, done: usize, total: usize| {
        let mut current = bar.borrow_mut();
        if current.as_ref().map(|(p, _)| *p) != Some(phase) {
            if let Some((_, pb)) = current.take() {
                pb.finish_and_clear();
            }
            *current = Some((phase, progress_bar(total as u64, phase.label())));
        }
        if let Some((_, pb)) = current.as_ref() {
            pb.set_length(total as u64);
            pb.set_position(done as u64);
        }
    };
    let start = Instant::now();
    let result = {
        let mut job = ops::Job {
            log: &mut log,
            progress: &mut progress,
            cancel: &cancel,
            max_freq_hz: FLASH_MAX_HZ.load(std::sync::atomic::Ordering::Relaxed),
        };
        f(&mut job)
    };
    if let Some((_, pb)) = bar.borrow_mut().take() {
        pb.finish_and_clear();
    }
    let value = result?;
    println!("Done in {:.1} s.", start.elapsed().as_secs_f64());
    Ok(value)
}

fn cmd_flash(
    file: &std::path::Path,
    device: &str,
    options: ops::FlashOptions,
    force: bool,
) -> Result<()> {
    let (bitstream, board) = prepare(file, device, force)?;
    run_job(|job| ops::program_flash(&board, &bitstream.data, options, job))
}

fn cmd_verify(file: &std::path::Path, device: &str) -> Result<()> {
    let (bitstream, board) = prepare(file, device, true)?;
    run_job(|job| ops::verify_flash(&board, &bitstream.data, job))
}

fn cmd_erase(device: &str) -> Result<()> {
    let board = select_board(device)?;
    run_job(|job| ops::erase_flash(&board, job))
}

fn cmd_read(file: &std::path::Path, size: Option<usize>, device: &str) -> Result<()> {
    let board = select_board(device)?;
    let data = run_job(|job| ops::read_flash(&board, size, job))?;
    std::fs::write(file, &data).with_context(|| format!("cannot write {}", file.display()))?;
    println!("Saved {} bytes to {}.", data.len(), file.display());
    Ok(())
}

fn cmd_nor_read(file: &std::path::Path, device: &str) -> Result<()> {
    let board = select_board(device)?;
    let data = run_job(|job| ops::read_nor(&board, job))?;
    std::fs::write(file, &data).with_context(|| format!("cannot write {}", file.display()))?;
    println!("Saved {} bytes to {}.", data.len(), file.display());
    Ok(())
}

fn cmd_nor_write(file: &std::path::Path, device: &str, verify: bool) -> Result<()> {
    let board = select_board(device)?;
    let data = std::fs::read(file).with_context(|| format!("cannot read {}", file.display()))?;
    run_job(|job| ops::write_nor(&board, &data, verify, job))
}
