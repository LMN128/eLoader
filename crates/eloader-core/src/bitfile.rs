// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! Bitstream files: Xilinx `.bit` (with header) and raw `.bin`.

use std::path::Path;

use serde::Serialize;

use crate::{Error, Result};

/// Configuration sync word that every 7-series bitstream contains near its start.
const SYNC_WORD: [u8; 4] = [0xAA, 0x99, 0x55, 0x66];

/// A loaded bitstream.
#[derive(Debug, Clone, Serialize)]
pub struct Bitstream {
    /// Header information (only for `.bit` files).
    pub header: Option<BitHeader>,
    /// Raw configuration data, as written to the flash / CFG_IN (MSB first per byte).
    #[serde(skip)]
    pub data: Vec<u8>,
}

/// Header fields of a `.bit` file.
#[derive(Debug, Clone, Default, Serialize)]
pub struct BitHeader {
    /// Design name and options, e.g. `top;UserID=0XFFFFFFFF;Version=2026.1`.
    pub design: String,
    /// Target part, e.g. `7a100tfgg484`.
    pub part: String,
    pub date: String,
    pub time: String,
}

impl Bitstream {
    /// Load a `.bit` or `.bin` file (decided by content, not by extension).
    pub fn load(path: &Path) -> Result<Bitstream> {
        let bytes = std::fs::read(path)
            .map_err(|e| Error::Other(format!("cannot read {}: {e}", path.display())))?;
        Self::parse(bytes)
    }

    /// Parse file content.
    pub fn parse(bytes: Vec<u8>) -> Result<Bitstream> {
        let bitstream = if is_bit_file(&bytes) {
            let (header, data) = parse_bit(&bytes)?;
            Bitstream {
                header: Some(header),
                data,
            }
        } else {
            Bitstream {
                header: None,
                data: bytes,
            }
        };
        if bitstream.data.is_empty() {
            return Err(Error::Other("bitstream is empty".into()));
        }
        if !bitstream.has_sync_word() {
            return Err(Error::Other(
                "no 7-series sync word (AA995566) found – not a Xilinx bitstream?".into(),
            ));
        }
        Ok(bitstream)
    }

    /// Value written to the USR_ACCESS (AXSS) register by the bitstream, e.g. the
    /// Vivado TIMESTAMP. Works for .bit and .bin files.
    pub fn usr_access(&self) -> Option<u32> {
        // Type 1 packet: write 1 word to register 0x0D (AXSS).
        const WRITE_AXSS: u32 = 0x3001_A001;
        let n = self.data.len().min(8192);
        let sync = self.data[..n].windows(4).position(|w| w == SYNC_WORD)?;
        let words = &self.data[sync..n];
        words
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_be_bytes(*c))
            .collect::<Vec<_>>()
            .windows(2)
            .find(|w| w[0] == WRITE_AXSS)
            .map(|w| w[1])
    }

    /// Build time: decoded USR_ACCESS TIMESTAMP, else the date/time of the .bit header.
    pub fn build_time(&self) -> Option<String> {
        if let Some(t) = self.usr_access().and_then(crate::xilinx::decode_timestamp) {
            return Some(t);
        }
        self.header
            .as_ref()
            .filter(|h| !h.date.is_empty())
            .map(|h| format!("{} {}", h.date.replace('/', "-"), h.time))
    }

    fn has_sync_word(&self) -> bool {
        let n = self.data.len().min(1024);
        self.data[..n].windows(4).any(|w| w == SYNC_WORD)
    }

    /// Check the `.bit` header part against an FPGA part such as `xc7a100tfgg484-1`.
    /// Returns `None` when there is no header to check.
    pub fn part_matches(&self, fpga: &str) -> Option<bool> {
        let header = self.header.as_ref()?;
        Some(normalize_part(&header.part) == normalize_part(fpga))
    }
}

/// `xc7a100tfgg484-1` / `7a100tfgg484` → `7a100tfgg484`.
pub fn normalize_part(part: &str) -> String {
    let p = part.trim().to_ascii_lowercase();
    let p = p.strip_prefix("xc").unwrap_or(&p);
    p.split('-').next().unwrap_or(p).to_string()
}

fn is_bit_file(bytes: &[u8]) -> bool {
    bytes.len() > 13
        && bytes[0] == 0x00
        && bytes[1] == 0x09
        && bytes[11] == 0x00
        && bytes[12] == 0x01
}

fn parse_bit(bytes: &[u8]) -> Result<(BitHeader, Vec<u8>)> {
    let bad = || Error::Other("corrupted .bit header".into());
    // 2-byte length (9) + 9 bytes of magic + 2-byte length (1).
    let mut pos = 13;
    let mut header = BitHeader::default();
    loop {
        let key = *bytes.get(pos).ok_or_else(bad)?;
        pos += 1;
        if key == b'e' {
            let len_bytes = bytes.get(pos..pos + 4).ok_or_else(bad)?;
            let len = u32::from_be_bytes(len_bytes.try_into().unwrap()) as usize;
            pos += 4;
            let data = bytes.get(pos..pos + len).ok_or_else(bad)?;
            return Ok((header, data.to_vec()));
        }
        let len_bytes = bytes.get(pos..pos + 2).ok_or_else(bad)?;
        let len = u16::from_be_bytes(len_bytes.try_into().unwrap()) as usize;
        pos += 2;
        let raw = bytes.get(pos..pos + len).ok_or_else(bad)?;
        pos += len;
        let text = String::from_utf8_lossy(raw)
            .trim_end_matches('\0')
            .to_string();
        match key {
            b'a' => header.design = text,
            b'b' => header.part = text,
            b'c' => header.date = text,
            b'd' => header.time = text,
            _ => return Err(bad()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(key: u8, text: &str) -> Vec<u8> {
        let mut v = vec![key];
        let mut t = text.as_bytes().to_vec();
        t.push(0);
        v.extend_from_slice(&(t.len() as u16).to_be_bytes());
        v.extend(t);
        v
    }

    fn sample_payload() -> Vec<u8> {
        let mut p = vec![0xFF; 16];
        p.extend_from_slice(&[0x00, 0x00, 0x00, 0xBB, 0x11, 0x22, 0x00, 0x44]);
        p.extend_from_slice(&[0xFF; 8]);
        p.extend_from_slice(&SYNC_WORD);
        p.extend_from_slice(&[0x20, 0x00, 0x00, 0x00]);
        // USR_ACCESS = 2026-11-22 17:11:20
        p.extend_from_slice(&0x3001_A001u32.to_be_bytes());
        let ts: u32 = (22 << 27) | (11 << 23) | (26 << 17) | (17 << 12) | (11 << 6) | 20;
        p.extend_from_slice(&ts.to_be_bytes());
        p
    }

    #[test]
    fn parse_bit_file() {
        let mut f = vec![
            0x00, 0x09, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x00, 0x00, 0x01,
        ];
        f.extend(field(b'a', "top;UserID=0XFFFFFFFF;Version=2026.1"));
        f.extend(field(b'b', "7a100tfgg484"));
        f.extend(field(b'c', "2026/12/01"));
        f.extend(field(b'd', "12:00:00"));
        let payload = sample_payload();
        f.push(b'e');
        f.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        f.extend_from_slice(&payload);

        let b = Bitstream::parse(f).unwrap();
        let h = b.header.as_ref().unwrap();
        assert_eq!(h.part, "7a100tfgg484");
        assert_eq!(h.date, "2026/12/01");
        assert_eq!(b.data, payload);
        assert_eq!(b.part_matches("xc7a100tfgg484-1"), Some(true));
        assert_eq!(b.part_matches("xc7a100tftg256-1"), Some(false));
        assert_eq!(b.build_time().as_deref(), Some("2026-11-22 17:11:20"));
    }

    #[test]
    fn parse_bin_file() {
        let b = Bitstream::parse(sample_payload()).unwrap();
        assert!(b.header.is_none());
        assert_eq!(b.part_matches("xc7a35tftg256-1"), None);
        assert!(Bitstream::parse(vec![0x12; 100]).is_err());
    }
}
