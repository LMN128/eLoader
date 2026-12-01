// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 8BC
//
//! High level operations shared by the CLI and the GUI.

use eloader_jtag::Jtag;

use crate::bitfile::{Bitstream, normalize_part};
use crate::detect::DetectedBoard;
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
