// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! FTDI D2XX backend.
//!
//! The library is loaded at runtime so the application starts even without it.
//! Search order: next to the executable, then the system search path.
//! Function signatures follow FTDI's public `ftd2xx.h`.

use std::ffi::{c_char, c_void};
use std::fmt;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use libloading::Library;

use crate::{Channel, Error, FtdiPort, Result};

type Handle = *mut c_void;
type FtStatus = u32;

#[cfg(windows)]
const LIB_NAMES: &[&str] = &["ftd2xx.dll", "ftd2xx64.dll"];
#[cfg(target_os = "macos")]
const LIB_NAMES: &[&str] = &["libftd2xx.dylib"];
#[cfg(all(unix, not(target_os = "macos")))]
const LIB_NAMES: &[&str] = &["libftd2xx.so", "libftd2xx.so.1"];

/// FT_DEVICE value of the FT2232H.
pub const FT_DEVICE_2232H: u32 = 6;
const FT_OPEN_BY_SERIAL_NUMBER: u32 = 1;
const FT_OPEN_BY_LOCATION: u32 = 4;
const FT_PURGE_RX: u32 = 1;
const FT_PURGE_TX: u32 = 2;
const FT_FLAGS_OPENED: u32 = 1;
const FT_IO_ERROR: FtStatus = 4;

/// D2XX status code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status(pub u32);

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.0 {
            0 => "FT_OK",
            1 => "FT_INVALID_HANDLE",
            2 => "FT_DEVICE_NOT_FOUND",
            3 => "FT_DEVICE_NOT_OPENED",
            4 => "FT_IO_ERROR",
            5 => "FT_INSUFFICIENT_RESOURCES",
            6 => "FT_INVALID_PARAMETER",
            7 => "FT_INVALID_BAUD_RATE",
            8 => "FT_DEVICE_NOT_OPENED_FOR_ERASE",
            9 => "FT_DEVICE_NOT_OPENED_FOR_WRITE",
            10 => "FT_FAILED_TO_WRITE_DEVICE",
            11 => "FT_EEPROM_READ_FAILED",
            12 => "FT_EEPROM_WRITE_FAILED",
            13 => "FT_EEPROM_ERASE_FAILED",
            14 => "FT_EEPROM_NOT_PRESENT",
            15 => "FT_EEPROM_NOT_PROGRAMMED",
            16 => "FT_INVALID_ARGS",
            17 => "FT_NOT_SUPPORTED",
            18 => "FT_OTHER_ERROR",
            19 => "FT_DEVICE_LIST_NOT_READY",
            _ => "FT_UNKNOWN",
        };
        write!(f, "{name} ({})", self.0)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DeviceListInfoNode {
    flags: u32,
    dev_type: u32,
    id: u32,
    loc_id: u32,
    serial_number: [c_char; 16],
    description: [c_char; 64],
    handle: Handle,
}

#[repr(C)]
#[derive(Default)]
struct EepromHeader {
    device_type: u32,
    vendor_id: u16,
    product_id: u16,
    ser_num_enable: u8,
    max_power: u16,
    self_powered: u8,
    remote_wakeup: u8,
    pull_down_enable: u8,
}

/// `FT_EEPROM_2232H` from ftd2xx.h.
#[repr(C)]
#[derive(Default)]
struct Eeprom2232h {
    common: EepromHeader,
    options: [u8; 21],
}

type FnCreateDeviceInfoList = unsafe extern "system" fn(*mut u32) -> FtStatus;
type FnGetDeviceInfoList = unsafe extern "system" fn(*mut DeviceListInfoNode, *mut u32) -> FtStatus;
type FnOpen = unsafe extern "system" fn(i32, *mut Handle) -> FtStatus;
type FnOpenEx = unsafe extern "system" fn(*mut c_void, u32, *mut Handle) -> FtStatus;
type FnHandle = unsafe extern "system" fn(Handle) -> FtStatus;
type FnHandleU32 = unsafe extern "system" fn(Handle, u32) -> FtStatus;
type FnHandleU32U32 = unsafe extern "system" fn(Handle, u32, u32) -> FtStatus;
type FnSetChars = unsafe extern "system" fn(Handle, u8, u8, u8, u8) -> FtStatus;
type FnHandleU8 = unsafe extern "system" fn(Handle, u8) -> FtStatus;
type FnSetBitMode = unsafe extern "system" fn(Handle, u8, u8) -> FtStatus;
type FnReadWrite = unsafe extern "system" fn(Handle, *mut c_void, u32, *mut u32) -> FtStatus;
type FnGetQueueStatus = unsafe extern "system" fn(Handle, *mut u32) -> FtStatus;
type FnGetLibraryVersion = unsafe extern "system" fn(*mut u32) -> FtStatus;
type FnEepromRead = unsafe extern "system" fn(
    Handle,
    *mut c_void,
    u32,
    *mut c_char,
    *mut c_char,
    *mut c_char,
    *mut c_char,
) -> FtStatus;

/// Loaded D2XX library with resolved entry points.
pub struct D2xx {
    _lib: Library,
    path: String,
    create_device_info_list: FnCreateDeviceInfoList,
    get_device_info_list: FnGetDeviceInfoList,
    open: FnOpen,
    open_ex: FnOpenEx,
    close: FnHandle,
    reset_device: FnHandle,
    purge: FnHandleU32,
    set_usb_parameters: FnHandleU32U32,
    set_chars: FnSetChars,
    set_timeouts: FnHandleU32U32,
    set_latency_timer: FnHandleU8,
    set_bit_mode: FnSetBitMode,
    write: FnReadWrite,
    read: FnReadWrite,
    get_queue_status: FnGetQueueStatus,
    get_library_version: Option<FnGetLibraryVersion>,
    eeprom_read: Option<FnEepromRead>,
    /// Windows only: forces the device to re-enumerate (a software replug).
    cycle_port: Option<FnHandle>,
    /// Windows only: USB port reset of the device.
    reset_port: Option<FnHandle>,
}

// The function pointers are plain C entry points; D2XX is thread safe per handle.
unsafe impl Send for D2xx {}
unsafe impl Sync for D2xx {}

static D2XX: OnceLock<std::result::Result<D2xx, String>> = OnceLock::new();

/// What the last USB recovery (FT_ResetPort / FT_CyclePort) reported.
static RECOVERY_NOTES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Take the notes of the USB recovery done when a broken port was closed.
pub fn take_recovery_notes() -> Vec<String> {
    std::mem::take(&mut *RECOVERY_NOTES.lock().unwrap())
}

fn check(call: &'static str, status: FtStatus) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(Error::D2xx {
            call,
            status: Status(status),
        })
    }
}

fn c_string(raw: &[c_char]) -> String {
    let bytes: Vec<u8> = raw
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).trim().to_string()
}

fn candidate_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        for name in LIB_NAMES {
            paths.push(dir.join(name));
        }
    }
    for name in LIB_NAMES {
        paths.push(PathBuf::from(name));
    }
    paths
}

impl D2xx {
    /// Load the library once and return a shared reference.
    pub fn get() -> Result<&'static D2xx> {
        D2XX.get_or_init(Self::load)
            .as_ref()
            .map_err(|e| Error::LibraryNotFound(e.clone()))
    }

    fn load() -> std::result::Result<D2xx, String> {
        let mut errors = Vec::new();
        for path in candidate_paths() {
            // Only try explicit paths that exist; bare names go to the system loader.
            if path.components().count() > 1 && !path.exists() {
                continue;
            }
            match unsafe { Library::new(&path) } {
                Ok(lib) => {
                    return Self::resolve(lib, path.display().to_string())
                        .map_err(|e| e.to_string());
                }
                Err(e) => errors.push(format!("{}: {e}", path.display())),
            }
        }
        Err(if errors.is_empty() {
            "no candidates".into()
        } else {
            errors.join("; ")
        })
    }

    fn resolve(lib: Library, path: String) -> Result<D2xx> {
        unsafe fn sym<T: Copy>(lib: &Library, name: &'static str) -> Result<T> {
            let bytes = format!("{name}\0");
            unsafe { lib.get::<T>(bytes.as_bytes()) }
                .map(|s| *s)
                .map_err(|_| Error::MissingSymbol(name))
        }
        unsafe {
            Ok(D2xx {
                create_device_info_list: sym(&lib, "FT_CreateDeviceInfoList")?,
                get_device_info_list: sym(&lib, "FT_GetDeviceInfoList")?,
                open: sym(&lib, "FT_Open")?,
                open_ex: sym(&lib, "FT_OpenEx")?,
                close: sym(&lib, "FT_Close")?,
                reset_device: sym(&lib, "FT_ResetDevice")?,
                purge: sym(&lib, "FT_Purge")?,
                set_usb_parameters: sym(&lib, "FT_SetUSBParameters")?,
                set_chars: sym(&lib, "FT_SetChars")?,
                set_timeouts: sym(&lib, "FT_SetTimeouts")?,
                set_latency_timer: sym(&lib, "FT_SetLatencyTimer")?,
                set_bit_mode: sym(&lib, "FT_SetBitMode")?,
                write: sym(&lib, "FT_Write")?,
                read: sym(&lib, "FT_Read")?,
                get_queue_status: sym(&lib, "FT_GetQueueStatus")?,
                get_library_version: sym(&lib, "FT_GetLibraryVersion").ok(),
                eeprom_read: sym(&lib, "FT_EEPROM_Read").ok(),
                cycle_port: sym(&lib, "FT_CyclePort").ok(),
                reset_port: sym(&lib, "FT_ResetPort").ok(),
                path,
                _lib: lib,
            })
        }
    }

    /// Path of the loaded library.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Library version as "major.minor.build".
    pub fn library_version(&self) -> Option<String> {
        let f = self.get_library_version?;
        let mut v = 0u32;
        (unsafe { f(&mut v) } == 0)
            .then(|| format!("{}.{}.{}", (v >> 16) & 0xff, (v >> 8) & 0xff, v & 0xff))
    }

    /// Enumerate all FTDI channels known to the driver.
    pub fn list_channels(&self) -> Result<Vec<ChannelInfo>> {
        let mut count = 0u32;
        check("FT_CreateDeviceInfoList", unsafe {
            (self.create_device_info_list)(&mut count)
        })?;
        if count == 0 {
            return Ok(Vec::new());
        }
        let empty = DeviceListInfoNode {
            flags: 0,
            dev_type: 0,
            id: 0,
            loc_id: 0,
            serial_number: [0; 16],
            description: [0; 64],
            handle: std::ptr::null_mut(),
        };
        let mut nodes = vec![empty; count as usize];
        check("FT_GetDeviceInfoList", unsafe {
            (self.get_device_info_list)(nodes.as_mut_ptr(), &mut count)
        })?;
        nodes.truncate(count as usize);
        Ok(nodes
            .iter()
            .enumerate()
            .map(|(index, n)| ChannelInfo {
                index: index as u32,
                in_use: n.flags & FT_FLAGS_OPENED != 0,
                device_type: n.dev_type,
                vid: (n.id >> 16) as u16,
                pid: (n.id & 0xffff) as u16,
                location: n.loc_id,
                serial: c_string(&n.serial_number),
                description: c_string(&n.description),
            })
            .collect())
    }

    /// Open a channel by its USB location (unique even when two boards share a serial
    /// number), else by its D2XX serial number, else by index.
    pub fn open(&'static self, channel: &ChannelInfo) -> Result<D2xxPort> {
        let mut handle: Handle = std::ptr::null_mut();
        if channel.location != 0 {
            check("FT_OpenEx", unsafe {
                (self.open_ex)(
                    channel.location as usize as *mut c_void,
                    FT_OPEN_BY_LOCATION,
                    &mut handle,
                )
            })?;
        } else if channel.serial.is_empty() {
            check("FT_Open", unsafe {
                (self.open)(channel.index as i32, &mut handle)
            })?;
        } else {
            let mut serial = channel.serial.clone().into_bytes();
            serial.push(0);
            check("FT_OpenEx", unsafe {
                (self.open_ex)(
                    serial.as_mut_ptr() as *mut c_void,
                    FT_OPEN_BY_SERIAL_NUMBER,
                    &mut handle,
                )
            })?;
        }
        Ok(D2xxPort {
            lib: self,
            handle,
            lost: false,
        })
    }
}

/// One FTDI channel as reported by `FT_GetDeviceInfoList`.
#[derive(Debug, Clone)]
pub struct ChannelInfo {
    pub index: u32,
    pub in_use: bool,
    pub device_type: u32,
    pub vid: u16,
    pub pid: u16,
    pub location: u32,
    /// Serial number including the D2XX channel letter (e.g. `FT1234A`).
    pub serial: String,
    /// Description including the D2XX channel suffix (e.g. `Alchitry Au A`).
    pub description: String,
}

impl ChannelInfo {
    /// Channel letter derived from the description / serial suffix.
    pub fn channel(&self) -> Option<Channel> {
        let suffix = |s: &str| -> Option<Channel> {
            if s.ends_with(" A") || (s.len() > 1 && s.ends_with('A')) {
                Some(Channel::A)
            } else if s.ends_with(" B") || (s.len() > 1 && s.ends_with('B')) {
                Some(Channel::B)
            } else {
                None
            }
        };
        if self.description.ends_with(" A") {
            Some(Channel::A)
        } else if self.description.ends_with(" B") {
            Some(Channel::B)
        } else {
            suffix(&self.serial)
        }
    }

    /// Description without the channel suffix.
    pub fn base_description(&self) -> &str {
        self.description
            .strip_suffix(" A")
            .or_else(|| self.description.strip_suffix(" B"))
            .unwrap_or(&self.description)
    }

    /// Serial number without the channel letter.
    pub fn base_serial(&self) -> &str {
        match self.channel() {
            Some(_) if self.serial.len() > 1 => &self.serial[..self.serial.len() - 1],
            _ => &self.serial,
        }
    }
}

/// EEPROM strings of a device.
#[derive(Debug, Clone, Default)]
pub struct EepromStrings {
    pub manufacturer: String,
    pub manufacturer_id: String,
    pub description: String,
    pub serial: String,
}

/// An open D2XX channel.
pub struct D2xxPort {
    lib: &'static D2xx,
    handle: Handle,
    /// FT_IO_ERROR was reported: the USB connection is broken.
    lost: bool,
}

// A D2XX handle may be used from another thread as long as it is not shared.
unsafe impl Send for D2xxPort {}

impl D2xxPort {
    /// Reset and configure the channel for MPSSE use.
    pub fn configure_for_mpsse(&mut self) -> Result<()> {
        let l = self.lib;
        check("FT_ResetDevice", unsafe { (l.reset_device)(self.handle) })?;
        check("FT_SetUSBParameters", unsafe {
            (l.set_usb_parameters)(self.handle, 65536, 65536)
        })?;
        check("FT_SetChars", unsafe {
            (l.set_chars)(self.handle, 0, 0, 0, 0)
        })?;
        check("FT_SetTimeouts", unsafe {
            (l.set_timeouts)(self.handle, 5000, 5000)
        })?;
        // 16 ms like the FTDI default (and Alchitry Loader): every read is flushed with
        // SEND_IMMEDIATE, so a shorter timer only adds USB traffic.
        self.set_latency_timer(16)?;
        self.purge()?;
        Ok(())
    }

    /// Read the EEPROM strings (FT2232H only).
    pub fn read_eeprom_strings(&mut self) -> Result<EepromStrings> {
        let f = self
            .lib
            .eeprom_read
            .ok_or(Error::MissingSymbol("FT_EEPROM_Read"))?;
        let mut data = Eeprom2232h::default();
        data.common.device_type = FT_DEVICE_2232H;
        let mut manufacturer = [0 as c_char; 64];
        let mut manufacturer_id = [0 as c_char; 64];
        let mut description = [0 as c_char; 128];
        let mut serial = [0 as c_char; 64];
        check("FT_EEPROM_Read", unsafe {
            f(
                self.handle,
                &mut data as *mut Eeprom2232h as *mut c_void,
                std::mem::size_of::<Eeprom2232h>() as u32,
                manufacturer.as_mut_ptr(),
                manufacturer_id.as_mut_ptr(),
                description.as_mut_ptr(),
                serial.as_mut_ptr(),
            )
        })?;
        Ok(EepromStrings {
            manufacturer: c_string(&manufacturer),
            manufacturer_id: c_string(&manufacturer_id),
            description: c_string(&description),
            serial: c_string(&serial),
        })
    }
}

impl D2xxPort {
    /// Check a status; on FT_IO_ERROR remember that the USB connection is broken.
    fn io(&mut self, call: &'static str, status: FtStatus) -> Result<()> {
        if status == FT_IO_ERROR {
            self.lost = true;
        }
        check(call, status)
    }
}

impl Drop for D2xxPort {
    fn drop(&mut self) {
        unsafe {
            if self.lost {
                // The driver blocks a channel after FT_IO_ERROR until the device is
                // replugged: reset the USB port, then make the device re-enumerate.
                let mut notes = Vec::new();
                match self.lib.reset_port {
                    Some(f) => notes.push(format!("FT_ResetPort: {}", Status(f(self.handle)))),
                    None => notes.push("FT_ResetPort not available".into()),
                }
                match self.lib.cycle_port {
                    Some(f) => notes.push(format!("FT_CyclePort: {}", Status(f(self.handle)))),
                    None => notes.push("FT_CyclePort not available".into()),
                }
                RECOVERY_NOTES.lock().unwrap().extend(notes);
            } else {
                (self.lib.set_bit_mode)(self.handle, 0, 0);
            }
            (self.lib.close)(self.handle);
        }
    }
}

impl FtdiPort for D2xxPort {
    fn write_all(&mut self, data: &[u8]) -> Result<()> {
        let mut offset = 0;
        while offset < data.len() {
            let chunk = &data[offset..];
            let mut written = 0u32;
            let status = unsafe {
                (self.lib.write)(
                    self.handle,
                    chunk.as_ptr() as *mut c_void,
                    chunk.len() as u32,
                    &mut written,
                )
            };
            self.io("FT_Write", status)?;
            if written == 0 {
                return Err(Error::Other("FT_Write wrote 0 bytes".into()));
            }
            offset += written as usize;
        }
        Ok(())
    }

    fn read_exact(&mut self, buf: &mut [u8], timeout: Duration) -> Result<()> {
        let start = Instant::now();
        let mut received = 0usize;
        while received < buf.len() {
            let available = self.rx_available()?;
            if available > 0 {
                let want = available.min(buf.len() - received);
                let mut got = 0u32;
                let status = unsafe {
                    (self.lib.read)(
                        self.handle,
                        buf[received..].as_mut_ptr() as *mut c_void,
                        want as u32,
                        &mut got,
                    )
                };
                self.io("FT_Read", status)?;
                received += got as usize;
            } else if start.elapsed() > timeout {
                return Err(Error::Timeout {
                    expected: buf.len(),
                    received,
                });
            } else {
                std::thread::sleep(Duration::from_micros(200));
            }
        }
        Ok(())
    }

    fn rx_available(&mut self) -> Result<usize> {
        let mut n = 0u32;
        let status = unsafe { (self.lib.get_queue_status)(self.handle, &mut n) };
        self.io("FT_GetQueueStatus", status)?;
        Ok(n as usize)
    }

    fn purge(&mut self) -> Result<()> {
        let status = unsafe { (self.lib.purge)(self.handle, FT_PURGE_RX | FT_PURGE_TX) };
        self.io("FT_Purge", status)
    }

    fn set_bit_mode(&mut self, mask: u8, mode: u8) -> Result<()> {
        check("FT_SetBitMode", unsafe {
            (self.lib.set_bit_mode)(self.handle, mask, mode)
        })
    }

    fn set_latency_timer(&mut self, ms: u8) -> Result<()> {
        check("FT_SetLatencyTimer", unsafe {
            (self.lib.set_latency_timer)(self.handle, ms)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eeprom_struct_matches_ftd2xx_h() {
        // FT_EEPROM_HEADER is 16 bytes, FT_EEPROM_2232H 40 bytes with default C packing.
        assert_eq!(std::mem::size_of::<EepromHeader>(), 16);
        assert_eq!(std::mem::size_of::<Eeprom2232h>(), 40);
    }

    #[test]
    fn channel_suffixes() {
        let c = ChannelInfo {
            index: 0,
            in_use: false,
            device_type: FT_DEVICE_2232H,
            vid: 0x0403,
            pid: 0x6010,
            location: 0,
            serial: "MB03U0001A".into(),
            description: "MB03+ Ultimate A".into(),
        };
        assert_eq!(c.channel(), Some(Channel::A));
        assert_eq!(c.base_description(), "MB03+ Ultimate");
        assert_eq!(c.base_serial(), "MB03U0001");
    }
}
