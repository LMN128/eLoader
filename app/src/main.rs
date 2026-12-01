// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 8BC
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

const VERSION: &str = env!("ELOADER_VERSION");

/// eLeMeNt Loader - load bitstreams into Alchitry and 8BC FPGA boards.
#[derive(Parser)]
#[command(name = "eloader", version = VERSION, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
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
}

/// Exit codes (docs/SPEC.md, 4.1).
mod exit {
    pub const ERROR: u8 = 1;
    pub const NOT_FOUND: u8 = 2;
    pub const MISMATCH: u8 = 3;
}

fn main() -> ExitCode {
    let cli = Cli::parse();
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
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:#}");
            let code = match e.downcast_ref::<Error>() {
                Some(Error::NoBoard | Error::BoardNotFound(_)) => exit::NOT_FOUND,
                Some(Error::IdcodeMismatch { .. } | Error::PartMismatch { .. }) => exit::MISMATCH,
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
