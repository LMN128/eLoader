// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! Supported boards (see docs/SPEC.md, section 2.1).

use serde::Serialize;

/// Static description of a supported board.
#[derive(Debug, Serialize)]
pub struct Board {
    /// Short identifier used on the command line (`--board`).
    pub id: &'static str,
    /// Human readable name.
    pub name: &'static str,
    /// FTDI EEPROM product description (without the D2XX channel suffix).
    pub ftdi_description: &'static str,
    /// Full FPGA part name.
    pub fpga: &'static str,
    /// Expected JTAG IDCODE (compared with [`crate::xilinx::IDCODE_MASK`]).
    pub idcode: u32,
    /// Bridge bitstream identifier (see docs/SPEC.md, chapter 5).
    pub bridge: &'static str,
    /// Bridge used when `bridge` has not been built yet (flash programming still works,
    /// board specific extras such as the second flash do not).
    pub bridge_fallback: Option<&'static str>,
    /// Parallel NOR flash reachable through the bridge (USER3), see [`crate::nor`].
    pub nor_flash: bool,
}

/// All supported boards.
///
/// Boards that share an IDCODE are told apart by `ftdi_description` only.
pub static BOARDS: &[Board] = &[
    Board {
        id: "au",
        name: "Alchitry Au",
        ftdi_description: "Alchitry Au",
        fpga: "xc7a35tftg256-1",
        idcode: 0x0362_D093,
        bridge: "a35t_256",
        bridge_fallback: None,
        nor_flash: false,
    },
    Board {
        id: "au-plus",
        name: "Alchitry Au+",
        ftdi_description: "Alchitry Au+",
        fpga: "xc7a100tftg256-1",
        idcode: 0x1363_1093,
        bridge: "a100t_256",
        bridge_fallback: None,
        nor_flash: false,
    },
    Board {
        id: "au-v2-35t",
        name: "Alchitry Au V2 35T",
        ftdi_description: "Alchitry Au V2",
        fpga: "xc7a35tftg256-2",
        idcode: 0x0362_D093,
        bridge: "a35t_256",
        bridge_fallback: None,
        nor_flash: false,
    },
    Board {
        id: "au-v2-50t",
        name: "Alchitry Au V2 50T",
        ftdi_description: "Alchitry Au V2 50T",
        fpga: "xc7a50tftg256-2",
        idcode: 0x0362_C093,
        bridge: "a50t_256",
        bridge_fallback: None,
        nor_flash: false,
    },
    Board {
        id: "pt-v2-100t",
        name: "Alchitry Pt V2 100T",
        ftdi_description: "Alchitry Pt V2",
        fpga: "xc7a100tfgg484-2",
        idcode: 0x1363_1093,
        bridge: "a100t_484",
        bridge_fallback: None,
        nor_flash: false,
    },
    Board {
        id: "pt-v2-200t",
        name: "Alchitry Pt V2 200T",
        ftdi_description: "Alchitry Pt V2 200T",
        fpga: "xc7a200tfbg484-2",
        idcode: 0x1363_6093,
        bridge: "a200t_484",
        bridge_fallback: None,
        nor_flash: false,
    },
    Board {
        id: "mb03u",
        name: "MB03+ Ultimate",
        ftdi_description: "MB03+ Ultimate",
        fpga: "xc7s50fgga484-1",
        // Verified on hardware (MB03+ Ultimate LMN128-050).
        idcode: 0x0362_F093,
        bridge: "s50_484",
        bridge_fallback: None,
        nor_flash: false,
    },
    Board {
        id: "retrocorex",
        name: "RetroCoreX",
        // EEPROM: manufacturer "LMN128", product description "RCX".
        ftdi_description: "RCX",
        fpga: "xc7a100tfgg484-1",
        idcode: 0x1363_1093,
        // Running light on LED0-LED7 and access to the parallel flash (FLASH1, SST39VF).
        bridge: "rcx",
        bridge_fallback: Some("a100t_484"),
        nor_flash: true,
    },
];

/// Find a board by its FTDI product description (case-insensitive, without channel suffix).
pub fn by_description(description: &str) -> Option<&'static Board> {
    BOARDS
        .iter()
        .find(|b| b.ftdi_description.eq_ignore_ascii_case(description.trim()))
}

/// Find a board by its command-line identifier or name.
pub fn by_id(id: &str) -> Option<&'static Board> {
    BOARDS
        .iter()
        .find(|b| b.id.eq_ignore_ascii_case(id) || b.name.eq_ignore_ascii_case(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup() {
        assert_eq!(by_description("MB03+ Ultimate").unwrap().id, "mb03u");
        assert_eq!(by_description("alchitry au v2").unwrap().id, "au-v2-35t");
        assert_eq!(by_id("PT-V2-100T").unwrap().name, "Alchitry Pt V2 100T");
        assert!(by_description("Something else").is_none());
    }

    #[test]
    fn ids_are_unique() {
        for (i, a) in BOARDS.iter().enumerate() {
            for b in &BOARDS[i + 1..] {
                assert_ne!(a.id, b.id);
                assert_ne!(a.ftdi_description, b.ftdi_description);
            }
        }
    }
}
