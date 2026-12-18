// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! Board detection (docs/SPEC.md, sections 2.2 and 2.3).

use std::collections::BTreeMap;

use eloader_ftdi::d2xx::{ChannelInfo, D2xx, FT_DEVICE_2232H};
use eloader_ftdi::usb::{self, UsbDeviceInfo, UsbPort};
use eloader_ftdi::{Channel, FtdiPort};
use eloader_jtag::Jtag;
use serde::Serialize;

use crate::boards::{self, Board};
use crate::{Error, Result};

/// One physical FT2232H based board.
#[derive(Debug, Clone, Serialize)]
pub struct DetectedBoard {
    /// Position in the detection list (used by `--device`).
    pub index: usize,
    /// Manufacturer string from the FTDI EEPROM (needs the device to be openable).
    pub manufacturer: Option<String>,
    /// Product description without the channel suffix.
    pub description: String,
    /// Serial number without the channel letter.
    pub serial: String,
    /// True when another application has the JTAG channel open.
    pub in_use: bool,
    /// Matching board from the board table.
    pub board: Option<&'static Board>,
    /// IDCODE read over JTAG (filled in by callers that probe the board, e.g. the GUI).
    pub jtag_idcode: Option<std::result::Result<u32, String>>,
    /// Running design (USERCODE, USR_ACCESS, …), filled in together with `jtag_idcode`.
    pub design: Option<crate::xilinx::DesignInfo>,
    /// USB access method used for this board ("d2xx" or "usb").
    pub backend: &'static str,
    #[serde(skip)]
    pub connection: Connection,
}

/// How a detected board is reached.
#[derive(Debug, Clone)]
pub enum Connection {
    /// FTDI D2XX driver: channel A (JTAG) and B (UART).
    D2xx {
        jtag: ChannelInfo,
        uart: Option<ChannelInfo>,
    },
    /// Direct USB access (nusb).
    Usb(UsbDeviceInfo),
}

/// USB access method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    D2xx,
    Usb,
}

impl Backend {
    /// Backend from the environment variable `ELOADER_BACKEND` (`d2xx` / `usb`),
    /// otherwise D2XX on Windows and direct USB elsewhere.
    pub fn selected() -> Backend {
        match std::env::var("ELOADER_BACKEND")
            .map(|v| v.to_ascii_lowercase())
            .as_deref()
        {
            Ok("d2xx") => Backend::D2xx,
            Ok("usb") => Backend::Usb,
            _ if cfg!(windows) => Backend::D2xx,
            _ => Backend::Usb,
        }
    }

    pub fn set(backend: Backend) {
        // SAFETY: called at start-up before other threads read the environment.
        unsafe {
            std::env::set_var(
                "ELOADER_BACKEND",
                match backend {
                    Backend::D2xx => "d2xx",
                    Backend::Usb => "usb",
                },
            )
        };
    }
}

impl DetectedBoard {
    /// Identifier that is unique among connected boards (serial + description).
    pub fn key(&self) -> String {
        format!("{}|{}", self.serial, self.description)
    }

    /// Board name or "Unknown board".
    pub fn board_name(&self) -> &str {
        self.board.map(|b| b.name).unwrap_or("Unknown board")
    }
}

/// Detect connected boards with the selected backend (see [`Backend::selected`]).
///
/// With D2XX and `read_eeprom` set, every free board is opened briefly to read its
/// manufacturer string (direct USB reads it from the string descriptors).
pub fn detect_boards(read_eeprom: bool) -> Result<Vec<DetectedBoard>> {
    let mut boards = match Backend::selected() {
        Backend::D2xx => detect_d2xx(read_eeprom)?,
        Backend::Usb => detect_usb()?,
    };
    for (i, b) in boards.iter_mut().enumerate() {
        b.index = i;
    }
    Ok(boards)
}

fn detect_usb() -> Result<Vec<DetectedBoard>> {
    let mut devices = usb::list_ft2232h()?;
    devices.sort_by(|a, b| a.location.cmp(&b.location));
    Ok(devices
        .into_iter()
        .map(|d| DetectedBoard {
            index: 0,
            manufacturer: Some(d.manufacturer.clone()).filter(|s| !s.is_empty()),
            board: boards::by_description(&d.product),
            description: d.product.clone(),
            serial: d.serial.clone(),
            in_use: false,
            jtag_idcode: None,
            design: None,
            backend: "usb",
            connection: Connection::Usb(d),
        })
        .collect())
}

fn detect_d2xx(read_eeprom: bool) -> Result<Vec<DetectedBoard>> {
    let d2xx = D2xx::get()?;
    let channels = d2xx.list_channels()?;

    // Group the two channels of each FT2232H by serial number (or location when unprogrammed).
    let mut groups: BTreeMap<String, (Option<ChannelInfo>, Option<ChannelInfo>)> = BTreeMap::new();
    for ch in channels {
        let is_2232h = ch.device_type == FT_DEVICE_2232H || (ch.vid == 0x0403 && ch.pid == 0x6010);
        if !is_2232h {
            continue;
        }
        // Serial numbers are not unique (e.g. Pt V2 and RetroCoreX both "000014"),
        // so the description is part of the key.
        let key = if ch.base_serial().is_empty() {
            format!("loc:{:08X}", ch.location & !0xF)
        } else {
            format!("{}|{}", ch.base_serial(), ch.base_description())
        };
        let entry = groups.entry(key).or_default();
        match ch.channel() {
            Some(Channel::B) => entry.1 = Some(ch),
            _ => {
                if entry.0.is_none() {
                    entry.0 = Some(ch)
                }
            }
        }
    }

    let mut boards = Vec::new();
    for (_, (a, b)) in groups {
        let Some(a) = a else { continue };
        let mut manufacturer = None;
        let mut eeprom_description = None;
        if read_eeprom
            && !a.in_use
            && let Ok(mut port) = d2xx.open(&a)
            && let Ok(strings) = port.read_eeprom_strings()
        {
            manufacturer = Some(strings.manufacturer).filter(|s| !s.is_empty());
            eeprom_description = Some(strings.description).filter(|s| !s.is_empty());
        }
        let description = eeprom_description.unwrap_or_else(|| a.base_description().to_string());
        boards.push(DetectedBoard {
            index: 0,
            manufacturer,
            board: boards::by_description(&description),
            serial: a.base_serial().to_string(),
            description,
            in_use: a.in_use,
            jtag_idcode: None,
            design: None,
            backend: "d2xx",
            connection: Connection::D2xx { jtag: a, uart: b },
        });
    }
    Ok(boards)
}

/// Select a board by index or serial number from a detection result.
pub fn select<'a>(boards: &'a [DetectedBoard], device: &str) -> Result<&'a DetectedBoard> {
    if boards.is_empty() {
        return Err(Error::NoBoard);
    }
    if let Ok(i) = device.parse::<usize>()
        && let Some(b) = boards.get(i)
    {
        return Ok(b);
    }
    boards
        .iter()
        .find(|b| b.serial.eq_ignore_ascii_case(device))
        .ok_or_else(|| Error::BoardNotFound(device.to_string()))
}

/// Read the FPGA IDCODE of a board (opens and closes the JTAG channel, 1 MHz).
/// Reading the IDCODE only resets the TAP; a running design is not affected.
pub fn probe_idcode(board: &DetectedBoard) -> Result<u32> {
    let mut jtag = open_jtag(board, 1_000_000)?;
    Ok(jtag.read_idcode()?)
}

/// Read the IDCODE and the running design information (USERCODE, USR_ACCESS, status).
/// Non-destructive: only the TAP and configuration registers are read.
pub fn probe(board: &DetectedBoard) -> Result<(u32, Option<crate::xilinx::DesignInfo>)> {
    let mut jtag = open_jtag(board, 1_000_000)?;
    let idcode = jtag.read_idcode()?;
    if idcode == 0 || idcode == 0xFFFF_FFFF {
        return Ok((idcode, None));
    }
    let design = crate::xilinx::read_design_info(&mut jtag).ok();
    Ok((idcode, design))
}

/// Open the JTAG channel of a board in MPSSE mode.
pub fn open_jtag(board: &DetectedBoard, freq_hz: u32) -> Result<Jtag> {
    let port: Box<dyn FtdiPort> = match &board.connection {
        Connection::D2xx { jtag, .. } => {
            let mut port = D2xx::get()?.open(jtag)?;
            port.configure_for_mpsse()?;
            Box::new(port)
        }
        Connection::Usb(device) => {
            let mut port = UsbPort::open(device, Channel::A)?;
            port.set_latency_timer(16)?;
            port.purge()?;
            Box::new(port)
        }
    };
    Ok(Jtag::new(port, freq_hz)?)
}
