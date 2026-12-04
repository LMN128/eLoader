// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! Direct USB backend (nusb, no FTDI driver needed) – default on Linux and macOS.
//!
//! Implements the small part of the FTDI vendor protocol the loader needs
//! (reset, purge, latency timer, bit mode) and the bulk data path, where every
//! IN packet starts with two modem-status bytes that are stripped here.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use nusb::transfer::{Buffer, Bulk, ControlOut, ControlType, In, Out, Recipient};
use nusb::{DeviceInfo, Endpoint, Interface, MaybeFuture};

use crate::{Channel, Error, FtdiPort, Result};

pub const FTDI_VID: u16 = 0x0403;
pub const FT2232H_PID: u16 = 0x6010;

const SIO_RESET: u8 = 0x00;
const SIO_SET_LATENCY_TIMER: u8 = 0x09;
const SIO_SET_BITMODE: u8 = 0x0B;
const RESET_SIO: u16 = 0;
const RESET_PURGE_RX: u16 = 1;
const RESET_PURGE_TX: u16 = 2;

const CONTROL_TIMEOUT: Duration = Duration::from_millis(500);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Bytes per bulk OUT transfer.
const WRITE_CHUNK: usize = 64 * 1024;
/// Packets per bulk IN transfer.
const READ_PACKETS: usize = 32;

fn usb_err(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Other(format!("USB {what}: {e}"))
}

/// One FT2232H found on the USB bus.
#[derive(Debug, Clone)]
pub struct UsbDeviceInfo {
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
    /// Bus and port path, unique per connected device.
    pub location: String,
    info: DeviceInfo,
}

/// List all FT2232H devices.
pub fn list_ft2232h() -> Result<Vec<UsbDeviceInfo>> {
    let devices = nusb::list_devices()
        .wait()
        .map_err(|e| usb_err("enumeration", e))?;
    Ok(devices
        .filter(|d| d.vendor_id() == FTDI_VID && d.product_id() == FT2232H_PID)
        .map(|d| {
            let ports: Vec<String> = d.port_chain().iter().map(|p| p.to_string()).collect();
            UsbDeviceInfo {
                manufacturer: d.manufacturer_string().unwrap_or("").trim().to_string(),
                product: d.product_string().unwrap_or("").trim().to_string(),
                serial: d.serial_number().unwrap_or("").trim().to_string(),
                location: format!("{}-{}", d.bus_id(), ports.join(".")),
                info: d,
            }
        })
        .collect())
}

/// An FTDI channel opened directly over USB.
pub struct UsbPort {
    interface: Interface,
    ep_out: Endpoint<Bulk, Out>,
    ep_in: Endpoint<Bulk, In>,
    /// wIndex of the FTDI vendor requests (1 = channel A, 2 = channel B).
    index: u16,
    max_packet: usize,
    rx: VecDeque<u8>,
}

impl UsbPort {
    /// Open one channel of an FT2232H. On Linux the `ftdi_sio` kernel driver is
    /// detached from this channel only (the other channel keeps its serial port).
    pub fn open(device: &UsbDeviceInfo, channel: Channel) -> Result<UsbPort> {
        let (number, ep_out, ep_in, index) = match channel {
            Channel::A => (0u8, 0x02u8, 0x81u8, 1u16),
            Channel::B => (1, 0x04, 0x83, 2),
        };
        let dev = device.info.open().wait().map_err(|e| usb_open_error(&e))?;
        let interface = dev
            .detach_and_claim_interface(number)
            .wait()
            .or_else(|_| dev.claim_interface(number).wait())
            .map_err(|e| usb_open_error(&e))?;
        let ep_out = interface
            .endpoint::<Bulk, Out>(ep_out)
            .map_err(|e| usb_err("endpoint OUT", e))?;
        let ep_in = interface
            .endpoint::<Bulk, In>(ep_in)
            .map_err(|e| usb_err("endpoint IN", e))?;
        let max_packet = ep_in.max_packet_size().max(64);
        let port = UsbPort {
            interface,
            ep_out,
            ep_in,
            index,
            max_packet,
            rx: VecDeque::new(),
        };
        port.control(SIO_RESET, RESET_SIO)?;
        Ok(port)
    }

    fn control(&self, request: u8, value: u16) -> Result<()> {
        self.interface
            .control_out(
                ControlOut {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Device,
                    request,
                    value,
                    index: self.index,
                    data: &[],
                },
                CONTROL_TIMEOUT,
            )
            .wait()
            .map_err(|e| usb_err("control transfer", e))
    }

    /// Read one bulk IN transfer and append the payload (without status bytes) to `rx`.
    fn fill(&mut self, timeout: Duration) -> Result<()> {
        let buf = Buffer::new(self.max_packet * READ_PACKETS);
        let completion = self.ep_in.transfer_blocking(buf, timeout);
        match completion.status {
            Ok(()) => {}
            Err(nusb::transfer::TransferError::Cancelled) => return Ok(()), // timeout
            Err(e) => return Err(usb_err("bulk read", e)),
        }
        for packet in completion.buffer.chunks(self.max_packet) {
            if packet.len() > 2 {
                self.rx.extend(&packet[2..]);
            }
        }
        Ok(())
    }
}

fn usb_open_error(e: &nusb::Error) -> Error {
    let mut text = format!("cannot open the USB device: {e}");
    if cfg!(target_os = "linux") {
        text.push_str(" – missing permissions? Run `eloader udev` for the udev rule");
    }
    Error::Other(text)
}

impl FtdiPort for UsbPort {
    fn write_all(&mut self, data: &[u8]) -> Result<()> {
        for chunk in data.chunks(WRITE_CHUNK) {
            let completion = self
                .ep_out
                .transfer_blocking(Buffer::from(chunk), WRITE_TIMEOUT);
            completion.status.map_err(|e| usb_err("bulk write", e))?;
        }
        Ok(())
    }

    fn read_exact(&mut self, buf: &mut [u8], timeout: Duration) -> Result<()> {
        let start = Instant::now();
        while self.rx.len() < buf.len() {
            let elapsed = start.elapsed();
            if elapsed > timeout {
                return Err(Error::Timeout {
                    expected: buf.len(),
                    received: self.rx.len(),
                });
            }
            self.fill((timeout - elapsed).min(Duration::from_millis(200)))?;
        }
        for b in buf.iter_mut() {
            *b = self.rx.pop_front().unwrap_or(0);
        }
        Ok(())
    }

    fn rx_available(&mut self) -> Result<usize> {
        Ok(self.rx.len())
    }

    fn purge(&mut self) -> Result<()> {
        self.control(SIO_RESET, RESET_PURGE_RX)?;
        self.control(SIO_RESET, RESET_PURGE_TX)?;
        self.rx.clear();
        Ok(())
    }

    fn set_bit_mode(&mut self, mask: u8, mode: u8) -> Result<()> {
        self.control(SIO_SET_BITMODE, ((mode as u16) << 8) | mask as u16)
    }

    fn set_latency_timer(&mut self, ms: u8) -> Result<()> {
        self.control(SIO_SET_LATENCY_TIMER, ms as u16)
    }
}

/// udev rule giving desktop users access to FT2232H boards (Linux).
pub const UDEV_RULE: &str = "# eLeMeNt Loader: access to FTDI FT2232H boards (Alchitry, eLeMeNt)\n\
SUBSYSTEM==\"usb\", ATTR{idVendor}==\"0403\", ATTR{idProduct}==\"6010\", MODE=\"0666\", TAG+=\"uaccess\"\n";
