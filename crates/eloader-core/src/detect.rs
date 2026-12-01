// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! Board detection (docs/SPEC.md, sections 2.2 and 2.3).

use std::collections::BTreeMap;

use eloader_ftdi::Channel;
use eloader_ftdi::d2xx::{ChannelInfo, D2xx, FT_DEVICE_2232H};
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
    #[serde(skip)]
    pub jtag_channel: ChannelInfo,
    #[serde(skip)]
    pub uart_channel: Option<ChannelInfo>,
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

/// Detect connected boards through D2XX.
///
/// When `read_eeprom` is set, every free board is opened briefly to read its
/// manufacturer string.
pub fn detect_boards(read_eeprom: bool) -> Result<Vec<DetectedBoard>> {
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
            jtag_channel: a,
            uart_channel: b,
        });
    }
    for (i, b) in boards.iter_mut().enumerate() {
        b.index = i;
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
    let d2xx = D2xx::get()?;
    let mut port = d2xx.open(&board.jtag_channel)?;
    port.configure_for_mpsse()?;
    Ok(Jtag::new(Box::new(port), freq_hz)?)
}
