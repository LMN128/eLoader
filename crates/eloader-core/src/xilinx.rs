// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 8BC
//
//! Xilinx 7-series helpers.

/// The upper 4 bits of an IDCODE are the silicon revision and are ignored.
pub const IDCODE_MASK: u32 = 0x0FFF_FFFF;

/// Known 7-series IDCODEs (revision bits cleared). Used for display only.
const PARTS: &[(u32, &str)] = &[
    (0x0362_E093, "xc7a15t"),
    (0x0362_D093, "xc7a35t"),
    (0x0362_C093, "xc7a50t"),
    (0x0363_2093, "xc7a75t"),
    (0x0363_1093, "xc7a100t"),
    (0x0363_6093, "xc7a200t"),
    (0x0362_2093, "xc7s6"),
    (0x0362_0093, "xc7s15"),
    (0x037C_4093, "xc7s25"),
    (0x0362_F093, "xc7s50"),
    (0x037C_8093, "xc7s75"),
    (0x037C_7093, "xc7s100"),
];

/// Part name for an IDCODE, or `"unknown"`.
pub fn part_name(idcode: u32) -> &'static str {
    let id = idcode & IDCODE_MASK;
    PARTS
        .iter()
        .find(|(c, _)| *c == id)
        .map(|(_, n)| *n)
        .unwrap_or("unknown")
}

/// True when two IDCODEs refer to the same part.
pub fn idcode_matches(a: u32, b: u32) -> bool {
    a & IDCODE_MASK == b & IDCODE_MASK
}

/// Silicon revision of an IDCODE.
pub fn revision(idcode: u32) -> u8 {
    (idcode >> 28) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(part_name(0x1363_1093), "xc7a100t");
        assert_eq!(part_name(0x0362_D093), "xc7a35t");
        assert!(idcode_matches(0x1363_1093, 0x0363_1093));
        assert_eq!(revision(0x1363_1093), 1);
    }
}
