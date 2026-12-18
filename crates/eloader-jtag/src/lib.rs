// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! JTAG TAP driver on top of an FTDI MPSSE port (IEEE 1149.1 state machine).

use std::time::Duration;

use eloader_ftdi::FtdiPort;
use eloader_ftdi::mpsse::{self, op};

pub use eloader_ftdi::Error;
pub type Result<T> = std::result::Result<T, Error>;

const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Largest payload of one MPSSE byte command.
const MAX_CHUNK: usize = 65536;
/// Payload size per command when reading back (keeps the FTDI RX buffer from overflowing).
const READ_CHUNK: usize = 4096;
/// Commands that need no answer are collected and sent in USB transfers of about this size
/// (instead of one transfer per command), see [`Jtag::flush`].
const WRITE_BUFFER: usize = 64 * 1024;

/// TAP controller states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    TestLogicReset,
    RunTestIdle,
    SelectDr,
    CaptureDr,
    ShiftDr,
    Exit1Dr,
    PauseDr,
    Exit2Dr,
    UpdateDr,
    SelectIr,
    CaptureIr,
    ShiftIr,
    Exit1Ir,
    PauseIr,
    Exit2Ir,
    UpdateIr,
}

impl State {
    const ALL: [State; 16] = [
        State::TestLogicReset,
        State::RunTestIdle,
        State::SelectDr,
        State::CaptureDr,
        State::ShiftDr,
        State::Exit1Dr,
        State::PauseDr,
        State::Exit2Dr,
        State::UpdateDr,
        State::SelectIr,
        State::CaptureIr,
        State::ShiftIr,
        State::Exit1Ir,
        State::PauseIr,
        State::Exit2Ir,
        State::UpdateIr,
    ];

    /// Next state for a given TMS value.
    pub fn next(self, tms: bool) -> State {
        use State::*;
        match (self, tms) {
            (TestLogicReset, false) => RunTestIdle,
            (TestLogicReset, true) => TestLogicReset,
            (RunTestIdle, false) => RunTestIdle,
            (RunTestIdle, true) => SelectDr,
            (SelectDr, false) => CaptureDr,
            (SelectDr, true) => SelectIr,
            (CaptureDr, false) => ShiftDr,
            (CaptureDr, true) => Exit1Dr,
            (ShiftDr, false) => ShiftDr,
            (ShiftDr, true) => Exit1Dr,
            (Exit1Dr, false) => PauseDr,
            (Exit1Dr, true) => UpdateDr,
            (PauseDr, false) => PauseDr,
            (PauseDr, true) => Exit2Dr,
            (Exit2Dr, false) => ShiftDr,
            (Exit2Dr, true) => UpdateDr,
            (UpdateDr, false) => RunTestIdle,
            (UpdateDr, true) => SelectDr,
            (SelectIr, false) => CaptureIr,
            (SelectIr, true) => TestLogicReset,
            (CaptureIr, false) => ShiftIr,
            (CaptureIr, true) => Exit1Ir,
            (ShiftIr, false) => ShiftIr,
            (ShiftIr, true) => Exit1Ir,
            (Exit1Ir, false) => PauseIr,
            (Exit1Ir, true) => UpdateIr,
            (PauseIr, false) => PauseIr,
            (PauseIr, true) => Exit2Ir,
            (Exit2Ir, false) => ShiftIr,
            (Exit2Ir, true) => UpdateIr,
            (UpdateIr, false) => RunTestIdle,
            (UpdateIr, true) => SelectDr,
        }
    }

    /// Shortest TMS sequence from `self` to `to` (breadth-first search over 16 states).
    pub fn path_to(self, to: State) -> Vec<bool> {
        if self == to {
            return Vec::new();
        }
        let idx = |s: State| State::ALL.iter().position(|&x| x == s).unwrap();
        let mut prev: [Option<(State, bool)>; 16] = [None; 16];
        let mut visited = [false; 16];
        let mut queue = std::collections::VecDeque::from([self]);
        visited[idx(self)] = true;
        while let Some(s) = queue.pop_front() {
            for tms in [false, true] {
                let n = s.next(tms);
                if !visited[idx(n)] {
                    visited[idx(n)] = true;
                    prev[idx(n)] = Some((s, tms));
                    if n == to {
                        let mut path = Vec::new();
                        let mut cur = n;
                        while let Some((p, t)) = prev[idx(cur)] {
                            path.push(t);
                            cur = p;
                            if cur == self {
                                break;
                            }
                        }
                        path.reverse();
                        return path;
                    }
                    queue.push_back(n);
                }
            }
        }
        unreachable!("every TAP state is reachable")
    }
}

/// JTAG driver owning an FTDI port in MPSSE mode.
pub struct Jtag {
    port: Box<dyn FtdiPort>,
    state: State,
    freq_hz: u32,
    /// MPSSE commands not sent yet.
    pending: Vec<u8>,
    /// Lengths (bits) of queued DR scans whose TDO has not been read yet.
    deferred: Vec<usize>,
}

impl Jtag {
    /// Initialise MPSSE for JTAG and reset the TAP.
    pub fn new(mut port: Box<dyn FtdiPort>, freq_hz: u32) -> Result<Jtag> {
        let actual = mpsse::init_jtag(port.as_mut(), freq_hz)?;
        let mut jtag = Jtag {
            port,
            state: State::TestLogicReset,
            freq_hz: actual,
            pending: Vec::with_capacity(WRITE_BUFFER + 16),
            deferred: Vec::new(),
        };
        jtag.reset()?;
        Ok(jtag)
    }

    /// Current TCK frequency in Hz.
    pub fn frequency(&self) -> u32 {
        self.freq_hz
    }

    /// Change the TCK frequency.
    pub fn set_frequency(&mut self, freq_hz: u32) -> Result<u32> {
        self.flush()?;
        self.freq_hz = mpsse::set_clock(self.port.as_mut(), freq_hz)?;
        Ok(self.freq_hz)
    }

    /// Send all queued commands to the FTDI chip.
    ///
    /// Commands without a reply are buffered; the buffer is sent when it is full, before
    /// every read and on drop. Call this before waiting for something a queued command
    /// starts (the order of commands on the wire never changes).
    pub fn flush(&mut self) -> Result<()> {
        if !self.pending.is_empty() {
            let result = self.port.write_all(&self.pending);
            self.pending.clear();
            result?;
        }
        Ok(())
    }

    /// Queue commands that need no answer.
    fn send(&mut self, cmd: &[u8]) -> Result<()> {
        if self.pending.len() + cmd.len() > WRITE_BUFFER {
            self.flush()?;
        }
        if cmd.len() >= WRITE_BUFFER {
            self.port.write_all(cmd)
        } else {
            self.pending.extend_from_slice(cmd);
            Ok(())
        }
    }

    /// Send queued commands plus `cmd` (which ends with SEND_IMMEDIATE) in one transfer.
    fn send_for_read(&mut self, cmd: &[u8]) -> Result<()> {
        if self.pending.len() + cmd.len() > WRITE_BUFFER {
            self.flush()?;
        }
        self.pending.extend_from_slice(cmd);
        self.flush()
    }

    /// Current TAP state.
    pub fn state(&self) -> State {
        self.state
    }

    /// Force Test-Logic-Reset (five TMS=1 clocks).
    pub fn reset(&mut self) -> Result<()> {
        self.clock_tms(&[true; 5])?;
        self.state = State::TestLogicReset;
        Ok(())
    }

    /// Move to a stable TAP state.
    pub fn goto(&mut self, to: State) -> Result<()> {
        let path = self.state.path_to(to);
        self.clock_tms(&path)?;
        self.state = to;
        Ok(())
    }

    /// Generate `count` TCK cycles in Run-Test/Idle.
    pub fn idle_clocks(&mut self, count: u32) -> Result<()> {
        self.goto(State::RunTestIdle)?;
        let mut bytes = count / 8;
        while bytes > 0 {
            let n = bytes.min(65536);
            let v = n - 1;
            self.send(&[op::CLOCK_BYTES, (v & 0xff) as u8, (v >> 8) as u8])?;
            bytes -= n;
        }
        let rem = count % 8;
        if rem > 0 {
            // Clock the remaining cycles with TMS low.
            self.send(&[op::TMS_OUT, (rem - 1) as u8, 0x00])?;
        }
        Ok(())
    }

    /// Shift an instruction (`bits` long, LSB first) and return to Run-Test/Idle.
    pub fn shift_ir(&mut self, bits: usize, tdi: &[u8]) -> Result<()> {
        self.goto(State::ShiftIr)?;
        self.shift(bits, tdi, false, |_| {})?;
        self.goto(State::RunTestIdle)
    }

    /// Shift an instruction and return the captured IR bits.
    pub fn shift_ir_read(&mut self, bits: usize, tdi: &[u8]) -> Result<Vec<u8>> {
        self.goto(State::ShiftIr)?;
        let out = self.shift(bits, tdi, true, |_| {})?;
        self.goto(State::RunTestIdle)?;
        Ok(out)
    }

    /// Shift a data register without reading TDO; `progress` receives the number of bytes sent.
    pub fn shift_dr(&mut self, bits: usize, tdi: &[u8], progress: impl FnMut(usize)) -> Result<()> {
        self.goto(State::ShiftDr)?;
        self.shift(bits, tdi, false, progress)?;
        self.goto(State::RunTestIdle)
    }

    /// Shift a data register and return TDO.
    pub fn shift_dr_read(&mut self, bits: usize, tdi: &[u8]) -> Result<Vec<u8>> {
        self.goto(State::ShiftDr)?;
        let out = self.shift(bits, tdi, true, |_| {})?;
        self.goto(State::RunTestIdle)?;
        Ok(out)
    }

    /// Queue a DR scan whose TDO is read later by [`Jtag::take_reads`].
    ///
    /// Many short scans can be queued and their results fetched in one USB round trip.
    /// Scans are limited to 64 KB; keep the total of queued TDO bytes moderate (a few KB).
    pub fn queue_dr_read(&mut self, bits: usize, tdi: &[u8]) -> Result<()> {
        assert!(bits > 1 && tdi.len() * 8 >= bits, "tdi too short");
        let full_bytes = (bits - 1) / 8;
        let rem_bits = (bits - 1) % 8;
        assert!(full_bytes <= MAX_CHUNK, "scan too long");
        self.goto(State::ShiftDr)?;
        let mut cmd = Vec::with_capacity(full_bytes + 12);
        if full_bytes > 0 {
            let v = full_bytes - 1;
            cmd.extend_from_slice(&[op::BYTES_IO, (v & 0xff) as u8, (v >> 8) as u8]);
            cmd.extend_from_slice(&tdi[..full_bytes]);
        }
        if rem_bits > 0 {
            cmd.extend_from_slice(&[op::BITS_IO, (rem_bits - 1) as u8, tdi[full_bytes]]);
        }
        let last_index = bits - 1;
        let last_bit = (tdi[last_index / 8] >> (last_index % 8)) & 1;
        cmd.extend_from_slice(&[op::TMS_IO, 0x00, 0x01 | (last_bit << 7)]);
        self.send(&cmd)?;
        self.state = self.state.next(true);
        self.deferred.push(bits);
        self.goto(State::RunTestIdle)
    }

    /// Read the TDO of all scans queued with [`Jtag::queue_dr_read`], in order.
    pub fn take_reads(&mut self) -> Result<Vec<Vec<u8>>> {
        let scans = std::mem::take(&mut self.deferred);
        if scans.is_empty() {
            return Ok(Vec::new());
        }
        self.send_for_read(&[op::SEND_IMMEDIATE])?;
        let raw_len: usize = scans
            .iter()
            .map(|&bits| (bits - 1) / 8 + usize::from((bits - 1) % 8 > 0) + 1)
            .sum();
        let mut raw = vec![0u8; raw_len];
        self.port.read_exact(&mut raw, READ_TIMEOUT)?;
        let mut pos = 0;
        let mut results = Vec::with_capacity(scans.len());
        for bits in scans {
            let full_bytes = (bits - 1) / 8;
            let rem_bits = (bits - 1) % 8;
            let mut out = vec![0u8; bits.div_ceil(8)];
            out[..full_bytes].copy_from_slice(&raw[pos..pos + full_bytes]);
            pos += full_bytes;
            if rem_bits > 0 {
                out[full_bytes] = raw[pos] >> (8 - rem_bits);
                pos += 1;
            }
            let last_index = bits - 1;
            out[last_index / 8] |= ((raw[pos] >> 7) & 1) << (last_index % 8);
            pos += 1;
            results.push(out);
        }
        Ok(results)
    }

    /// Read the 32-bit IDCODE of the first device in the chain (selected by Test-Logic-Reset).
    pub fn read_idcode(&mut self) -> Result<u32> {
        self.reset()?;
        self.goto(State::ShiftDr)?;
        let out = self.shift(32, &[0xff; 4], true, |_| {})?;
        self.goto(State::RunTestIdle)?;
        Ok(u32::from_le_bytes([out[0], out[1], out[2], out[3]]))
    }

    /// Clock TMS bits (TDI held high) without reading.
    fn clock_tms(&mut self, tms: &[bool]) -> Result<()> {
        let mut cmd = Vec::new();
        for chunk in tms.chunks(6) {
            let mut bits = 0u8;
            for (i, &t) in chunk.iter().enumerate() {
                if t {
                    bits |= 1 << i;
                }
            }
            // Bit 7 drives TDI during the TMS clocks; keep it high.
            cmd.extend_from_slice(&[op::TMS_OUT, (chunk.len() - 1) as u8, bits | 0x80]);
        }
        if !cmd.is_empty() {
            self.send(&cmd)?;
        }
        Ok(())
    }

    /// Shift `bits` bits in Shift-DR/IR; the last bit leaves the shift state (-> Exit1).
    fn shift(
        &mut self,
        bits: usize,
        tdi: &[u8],
        read: bool,
        mut progress: impl FnMut(usize),
    ) -> Result<Vec<u8>> {
        assert!(
            matches!(self.state, State::ShiftDr | State::ShiftIr),
            "not in a shift state"
        );
        assert!(bits > 0 && tdi.len() * 8 >= bits, "tdi too short");

        let full_bytes = (bits - 1) / 8;
        let rem_bits = (bits - 1) % 8;
        let mut out = vec![0u8; bits.div_ceil(8)];

        // Whole bytes.
        let chunk_size = if read { READ_CHUNK } else { MAX_CHUNK };
        let mut offset = 0;
        while offset < full_bytes {
            let n = (full_bytes - offset).min(chunk_size);
            let v = n - 1;
            let mut cmd = Vec::with_capacity(n + 4);
            cmd.extend_from_slice(&[
                if read { op::BYTES_IO } else { op::BYTES_OUT },
                (v & 0xff) as u8,
                (v >> 8) as u8,
            ]);
            cmd.extend_from_slice(&tdi[offset..offset + n]);
            if read {
                cmd.push(op::SEND_IMMEDIATE);
                self.send_for_read(&cmd)?;
            } else {
                self.send(&cmd)?;
            }
            if read {
                self.port
                    .read_exact(&mut out[offset..offset + n], READ_TIMEOUT)?;
            }
            offset += n;
            progress(offset);
        }

        // Remaining bits except the last one.
        let mut cmd = Vec::new();
        let mut reads = 0;
        if rem_bits > 0 {
            cmd.extend_from_slice(&[
                if read { op::BITS_IO } else { op::BITS_OUT },
                (rem_bits - 1) as u8,
                tdi[full_bytes],
            ]);
            if read {
                reads += 1;
            }
        }
        // Last bit together with TMS=1.
        let last_index = bits - 1;
        let last_bit = (tdi[last_index / 8] >> (last_index % 8)) & 1;
        cmd.extend_from_slice(&[
            if read { op::TMS_IO } else { op::TMS_OUT },
            0x00,
            0x01 | (last_bit << 7),
        ]);
        if read {
            reads += 1;
            cmd.push(op::SEND_IMMEDIATE);
            self.send_for_read(&cmd)?;
        } else {
            self.send(&cmd)?;
        }

        if read {
            let mut tail = [0u8; 2];
            self.port.read_exact(&mut tail[..reads], READ_TIMEOUT)?;
            let mut i = 0;
            if rem_bits > 0 {
                out[full_bytes] = tail[0] >> (8 - rem_bits);
                i = 1;
            }
            let tdo_last = (tail[i] >> 7) & 1;
            out[last_index / 8] |= tdo_last << (last_index % 8);
        }

        self.state = self.state.next(true);
        Ok(out)
    }
}

impl Drop for Jtag {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_paths() {
        assert_eq!(
            State::TestLogicReset.path_to(State::ShiftDr),
            vec![false, true, false, false]
        );
        assert_eq!(
            State::TestLogicReset.path_to(State::ShiftIr),
            vec![false, true, true, false, false]
        );
        assert_eq!(
            State::Exit1Dr.path_to(State::RunTestIdle),
            vec![true, false]
        );
        assert_eq!(
            State::RunTestIdle.path_to(State::RunTestIdle),
            Vec::<bool>::new()
        );
    }
}

#[cfg(test)]
mod mock_tests {
    use super::*;
    use std::collections::VecDeque;

    /// Port that records writes and replays prepared read data.
    struct MockPort {
        written: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        reads: VecDeque<u8>,
    }

    impl FtdiPort for MockPort {
        fn write_all(&mut self, data: &[u8]) -> Result<()> {
            self.written.lock().unwrap().extend_from_slice(data);
            Ok(())
        }
        fn read_exact(&mut self, buf: &mut [u8], _timeout: Duration) -> Result<()> {
            for b in buf.iter_mut() {
                *b = self.reads.pop_front().expect("unexpected read");
            }
            Ok(())
        }
        fn rx_available(&mut self) -> Result<usize> {
            Ok(self.reads.len())
        }
        fn purge(&mut self) -> Result<()> {
            Ok(())
        }
        fn set_bit_mode(&mut self, _mask: u8, _mode: u8) -> Result<()> {
            Ok(())
        }
        fn set_latency_timer(&mut self, _ms: u8) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn idcode_assembly() {
        // IDCODE 0x13631093: bytes 93 10 63, then 7 bits of 0x13 (MSB aligned), then bit 31 (0).
        let reads = VecDeque::from(vec![0xFA, 0xAA, 0x93, 0x10, 0x63, 0x13 << 1, 0x00]);
        let written = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let port = MockPort {
            written: written.clone(),
            reads,
        };
        let mut jtag = Jtag::new(Box::new(port), 1_000_000).unwrap();
        assert_eq!(jtag.read_idcode().unwrap(), 0x1363_1093);
        assert_eq!(jtag.state(), State::RunTestIdle);
        let w = written.lock().unwrap();
        // Byte shift of 3 bytes with read, 7-bit shift, last bit with TMS.
        let pos = w
            .windows(3)
            .position(|x| x == [op::BYTES_IO, 0x02, 0x00])
            .unwrap();
        assert_eq!(&w[pos + 3..pos + 6], &[0xFF, 0xFF, 0xFF]);
        assert!(w.windows(2).any(|x| x == [op::BITS_IO, 0x06]));
        assert!(w.windows(3).any(|x| x == [op::TMS_IO, 0x00, 0x81]));
    }

    #[test]
    fn queued_reads() {
        // Two 32-bit scans returning 0x13631093 and 0x80000001.
        let reads = VecDeque::from(vec![
            0xFA,
            0xAA, // MPSSE sync
            0x93,
            0x10,
            0x63,
            0x13 << 1,
            0x00, // scan 1
            0x01,
            0x00,
            0x00,
            0x00,
            0x80, // scan 2: bits 0..30, then bit 31 = 1
        ]);
        let written = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let port = MockPort {
            written: written.clone(),
            reads,
        };
        let mut jtag = Jtag::new(Box::new(port), 1_000_000).unwrap();
        jtag.goto(State::RunTestIdle).unwrap();
        jtag.queue_dr_read(32, &[0; 4]).unwrap();
        jtag.idle_clocks(16).unwrap();
        jtag.queue_dr_read(32, &[0; 4]).unwrap();
        assert_eq!(jtag.state(), State::RunTestIdle);
        let r = jtag.take_reads().unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(
            u32::from_le_bytes(r[0][..4].try_into().unwrap()),
            0x1363_1093
        );
        assert_eq!(
            u32::from_le_bytes(r[1][..4].try_into().unwrap()),
            0x8000_0001
        );
    }

    /// Port that counts write transfers.
    struct CountingPort {
        transfers: std::sync::Arc<std::sync::Mutex<Vec<usize>>>,
    }

    impl FtdiPort for CountingPort {
        fn write_all(&mut self, data: &[u8]) -> Result<()> {
            self.transfers.lock().unwrap().push(data.len());
            Ok(())
        }
        fn read_exact(&mut self, buf: &mut [u8], _timeout: Duration) -> Result<()> {
            // Answer the MPSSE sync during init; everything else reads zeros.
            if buf.len() == 2 {
                buf.copy_from_slice(&[0xFA, op::BAD_COMMAND]);
            } else {
                buf.fill(0);
            }
            Ok(())
        }
        fn rx_available(&mut self) -> Result<usize> {
            Ok(0)
        }
        fn purge(&mut self) -> Result<()> {
            Ok(())
        }
        fn set_bit_mode(&mut self, _mask: u8, _mode: u8) -> Result<()> {
            Ok(())
        }
        fn set_latency_timer(&mut self, _ms: u8) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn writes_are_batched() {
        let transfers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let port = CountingPort {
            transfers: transfers.clone(),
        };
        let mut jtag = Jtag::new(Box::new(port), 1_000_000).unwrap();
        jtag.flush().unwrap();
        let before = transfers.lock().unwrap().len();
        // 100 small write-only shifts with idle clocks in between: nothing sent yet.
        for _ in 0..100 {
            jtag.shift_dr(64, &[0x55; 8], |_| {}).unwrap();
            jtag.idle_clocks(1000).unwrap();
        }
        assert_eq!(transfers.lock().unwrap().len(), before);
        // A read sends everything queued in one transfer, together with the read command.
        jtag.shift_dr_read(8, &[0]).unwrap();
        let t = transfers.lock().unwrap();
        assert_eq!(t.len(), before + 1);
        assert!(t[before] > 100 * 10);
    }
}
