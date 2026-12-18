// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! FTDI access for eLeMeNt Loader.
//!
//! * [`d2xx`] – FTDI D2XX driver, loaded at runtime (`ftd2xx.dll` / `libftd2xx`).
//! * [`usb`] – direct USB access (nusb), no FTDI driver needed.
//! * [`mpsse`] – MPSSE engine setup and clock configuration (FTDI AN_108).
//!
//! Additional permission under GNU GPL version 3 section 7: linking this code with the
//! FTDI D2XX library (or a modified version of it), and distributing the result, is
//! permitted; the terms of the FTDI licence apply to the D2XX library itself.

pub mod d2xx;
pub mod mpsse;
pub mod usb;

use std::time::Duration;

/// Errors reported by the FTDI layer.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("FTDI D2XX library not found ({0})")]
    LibraryNotFound(String),
    #[error("FTDI D2XX library is missing function {0}")]
    MissingSymbol(&'static str),
    #[error("{call} failed: {status}")]
    D2xx {
        call: &'static str,
        status: d2xx::Status,
    },
    #[error("timeout: expected {expected} bytes, received {received}")]
    Timeout { expected: usize, received: usize },
    #[error("MPSSE synchronisation failed")]
    MpsseSync,
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// The USB connection broke during a transfer (D2XX FT_IO_ERROR).
    pub fn is_usb_lost(&self) -> bool {
        matches!(self, Error::D2xx { status, .. } if status.0 == 4)
    }
}

/// FTDI channel of a multi-interface chip (FT2232H has A and B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    A,
    B,
}

/// A byte-stream connection to one FTDI channel.
///
/// Implemented by the D2XX backend now and by a direct USB backend later.
pub trait FtdiPort: Send {
    /// Write all bytes.
    fn write_all(&mut self, data: &[u8]) -> Result<()>;
    /// Read exactly `buf.len()` bytes or fail after `timeout`.
    fn read_exact(&mut self, buf: &mut [u8], timeout: Duration) -> Result<()>;
    /// Number of bytes waiting in the receive buffer.
    fn rx_available(&mut self) -> Result<usize>;
    /// Drop pending data in both directions.
    fn purge(&mut self) -> Result<()>;
    /// Select a bit mode (0x00 reset, 0x02 MPSSE, …).
    fn set_bit_mode(&mut self, mask: u8, mode: u8) -> Result<()>;
    /// Set the USB latency timer in milliseconds.
    fn set_latency_timer(&mut self, ms: u8) -> Result<()>;
}
