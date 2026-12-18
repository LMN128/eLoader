// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! Boards, board detection and FPGA operations for eLeMeNt Loader.

pub mod bitfile;
pub mod boards;
pub mod detect;
pub mod flash;
pub mod nor;
pub mod ops;
pub mod xilinx;

pub use boards::{BOARDS, Board};
pub use detect::{
    Backend, Connection, DetectedBoard, detect_boards, open_jtag, probe, probe_idcode, select,
};

/// Errors reported by the core.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Ftdi(#[from] eloader_ftdi::Error),
    #[error("no board found")]
    NoBoard,
    #[error("board {0} not found")]
    BoardNotFound(String),
    #[error(
        "IDCODE mismatch: expected {expected:08X} ({expected_part}), read {read:08X} ({read_part})"
    )]
    IdcodeMismatch {
        expected: u32,
        expected_part: &'static str,
        read: u32,
        read_part: &'static str,
    },
    #[error("bitstream is for {file}, but the board has {board} (use --force to override)")]
    PartMismatch { file: String, board: String },
    #[error("verify failed at 0x{address:06X}: expected {expected:02X}, read {read:02X}")]
    VerifyFailed {
        address: usize,
        expected: u8,
        read: u8,
    },
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// The USB connection broke during a transfer; see [`ops`] for the automatic retry.
    pub fn is_usb_lost(&self) -> bool {
        matches!(self, Error::Ftdi(e) if e.is_usb_lost())
    }
}
