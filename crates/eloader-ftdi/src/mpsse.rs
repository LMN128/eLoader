// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! MPSSE engine helpers for FT2232H (see FTDI AN_108 "Command Processor for MPSSE").

use std::time::Duration;

use crate::{Error, FtdiPort, Result};

/// MPSSE opcodes used by the loader.
pub mod op {
    /// Clock data bytes out on -ve edge, LSB first, no read.
    pub const BYTES_OUT: u8 = 0x19;
    /// Clock data bits out on -ve edge, LSB first, no read.
    pub const BITS_OUT: u8 = 0x1B;
    /// Clock data bytes out on -ve edge, in on +ve edge, LSB first.
    pub const BYTES_IO: u8 = 0x39;
    /// Clock data bits out on -ve edge, in on +ve edge, LSB first.
    pub const BITS_IO: u8 = 0x3B;
    /// Clock TMS bits out on -ve edge, no read (bit 7 of the data byte drives TDI).
    pub const TMS_OUT: u8 = 0x4B;
    /// Clock TMS bits out on -ve edge, read TDO on +ve edge.
    pub const TMS_IO: u8 = 0x6B;
    /// Set data bits, low byte (ADBUS): value, direction.
    pub const SET_LOW: u8 = 0x80;
    /// Set data bits, high byte (ACBUS): value, direction.
    pub const SET_HIGH: u8 = 0x82;
    /// Disconnect TDI from TDO (loopback off).
    pub const LOOPBACK_OFF: u8 = 0x85;
    /// Set TCK divisor.
    pub const SET_DIVISOR: u8 = 0x86;
    /// Send the read buffer back to the host immediately.
    pub const SEND_IMMEDIATE: u8 = 0x87;
    /// Disable the divide-by-5 prescaler (60 MHz base clock).
    pub const DIV5_OFF: u8 = 0x8A;
    /// Disable 3-phase data clocking.
    pub const THREE_PHASE_OFF: u8 = 0x8D;
    /// Clock for n x 8 bits with no data transfer.
    pub const CLOCK_BYTES: u8 = 0x8F;
    /// Disable adaptive clocking.
    pub const ADAPTIVE_OFF: u8 = 0x97;
    /// Deliberately invalid opcode used for synchronisation.
    pub const BAD_COMMAND: u8 = 0xAA;
}

/// ADBUS pin assignment for JTAG.
pub mod pin {
    pub const TCK: u8 = 0x01;
    pub const TDI: u8 = 0x02;
    pub const TDO: u8 = 0x04;
    pub const TMS: u8 = 0x08;
}

/// Base clock of the FT2232H MPSSE with the /5 prescaler disabled.
pub const BASE_CLOCK_HZ: u32 = 60_000_000;

/// Divisor for the requested TCK frequency: TCK = 60 MHz / ((1 + divisor) * 2).
/// Returns the divisor and the actual frequency (never above the request).
pub fn clock_divisor(freq_hz: u32) -> (u16, u32) {
    let freq_hz = freq_hz.clamp(1, BASE_CLOCK_HZ / 2);
    let div = (BASE_CLOCK_HZ / 2)
        .div_ceil(freq_hz)
        .saturating_sub(1)
        .min(0xFFFF);
    (div as u16, BASE_CLOCK_HZ / ((1 + div) * 2))
}

/// Put the port into MPSSE mode, synchronise and configure it for JTAG.
pub fn init_jtag(port: &mut dyn FtdiPort, freq_hz: u32) -> Result<u32> {
    port.set_bit_mode(0x00, 0x00)?; // reset
    port.set_bit_mode(0x00, 0x02)?; // MPSSE
    // Let the chip settle after the mode change (Alchitry Loader waits 100 ms too).
    std::thread::sleep(Duration::from_millis(100));
    port.purge()?;
    sync(port)?;

    let (div, actual) = clock_divisor(freq_hz);
    port.write_all(&[
        op::DIV5_OFF,
        op::ADAPTIVE_OFF,
        op::THREE_PHASE_OFF,
        // TMS high, TCK/TDI low; TCK, TDI, TMS outputs, TDO input.
        op::SET_LOW,
        pin::TMS,
        pin::TCK | pin::TDI | pin::TMS,
        op::SET_HIGH,
        0x00,
        0x00,
        op::SET_DIVISOR,
        (div & 0xff) as u8,
        (div >> 8) as u8,
        op::LOOPBACK_OFF,
    ])?;
    Ok(actual)
}

/// Change the TCK frequency; returns the actual frequency.
pub fn set_clock(port: &mut dyn FtdiPort, freq_hz: u32) -> Result<u32> {
    let (div, actual) = clock_divisor(freq_hz);
    port.write_all(&[op::SET_DIVISOR, (div & 0xff) as u8, (div >> 8) as u8])?;
    Ok(actual)
}

/// Send a bad opcode and wait for the 0xFA echo that confirms MPSSE is in sync.
fn sync(port: &mut dyn FtdiPort) -> Result<()> {
    port.write_all(&[op::BAD_COMMAND, op::SEND_IMMEDIATE])?;
    let mut buf = [0u8; 2];
    port.read_exact(&mut buf, Duration::from_millis(500))
        .map_err(|_| Error::MpsseSync)?;
    if buf == [0xFA, op::BAD_COMMAND] {
        Ok(())
    } else {
        Err(Error::MpsseSync)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn divisor() {
        assert_eq!(clock_divisor(30_000_000), (0, 30_000_000));
        assert_eq!(clock_divisor(10_000_000), (2, 10_000_000));
        assert_eq!(clock_divisor(1_000_000), (29, 1_000_000));
        // 1.5 MHz -> 60/(2*20) = 1.5 MHz
        assert_eq!(clock_divisor(1_500_000), (19, 1_500_000));
        // Never faster than requested.
        let (_, f) = clock_divisor(7_000_000);
        assert!(f <= 7_000_000);
    }
}
