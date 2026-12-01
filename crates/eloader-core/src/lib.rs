// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 8BC
//
//! Boards, board detection and FPGA operations for eLeMeNt Loader.

pub mod boards;
pub mod detect;
pub mod xilinx;

pub use boards::{BOARDS, Board};
pub use detect::{DetectedBoard, detect_boards, open_jtag, select};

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
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;
