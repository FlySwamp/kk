//! HDR of the screen. Windows keeps it on or off for everything a screen shows: KK turns it on for a
//! video, and gives back what it found.

use std::sync::{Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use tokio::sync::oneshot::{Receiver, channel};
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes,
    QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LUID};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
};

// Of Windows 11 24H2, not in the `windows` crate yet. The older ones take "wide colors" for HDR.
// shortcut: an older Windows has no HDR button, use the older calls there if KK must run on one.
const READ: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(15);
const WRITE: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(16);
const CAN: u32 = 1 << 4;
const IS_ON: u32 = 1 << 5;

/// `DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO_2`
#[repr(C)]
#[derive(Default)]
struct Read {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    flags: u32,
    encoding: i32,
    bits: u32,
    mode: i32,
}

/// `DISPLAYCONFIG_SET_HDR_STATE`
#[repr(C)]
#[derive(Default)]
struct Write {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    on: u32,
}

/// The last change asked. Each one waits for the one before: the screen is black for a second or
/// two, and Windows must end in the state asked last.
static LAST: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

#[derive(Debug, Clone, Copy)]
pub struct Screen {
    adapter: LUID,
    id: u32,
}

impl Screen {
    /// The one that shows this window.
    pub fn of(window: HWND) -> Option<Self> {
        let mut monitor = MONITORINFOEXW::default();
        monitor.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: the size says that the name of the screen fits behind.
        let known = unsafe {
            let place = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
            GetMonitorInfoW(place, (&raw mut monitor).cast())
        };
        known.ok().ok()?;
        all().into_iter().find_map(|path| {
            let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            let source = path.sourceInfo;
            name.header = header::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(
                DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                source.adapterId,
                source.id,
            );
            // SAFETY: the header says what it is and its size.
            let read = unsafe { DisplayConfigGetDeviceInfo(&raw mut name.header) };
            (read == 0 && name.viewGdiDeviceName == monitor.szDevice).then_some(Self {
                adapter: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            })
        })
    }

    /// `None`: this screen has no HDR.
    pub fn hdr(self) -> Option<bool> {
        let mut state = Read {
            header: header::<Read>(READ, self.adapter, self.id),
            ..Read::default()
        };
        // SAFETY: the header says what it is and its size.
        let read = unsafe { DisplayConfigGetDeviceInfo(&raw mut state.header) };
        (read == 0 && state.flags & CAN != 0).then_some(state.flags & IS_ON != 0)
    }

    /// Away from the interface: Windows answers once the screen has changed.
    pub fn set(self, on: bool) -> Receiver<()> {
        let (done, changed) = channel();
        // A script that drives a hidden window leaves the screen of the user alone.
        if cfg!(feature = "driver") {
            crate::mark(if on { "HDR on" } else { "HDR off" });
            return changed;
        }
        let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        let before = last.take();
        *last = Some(thread::spawn(move || {
            if let Some(before) = before {
                let _ = before.join();
            }
            if self.hdr() == Some(!on) {
                self.write(on);
            }
            let _ = done.send(());
        }));
        changed
    }

    fn write(self, on: bool) -> bool {
        let state = Write {
            header: header::<Write>(WRITE, self.adapter, self.id),
            on: on.into(),
        };
        // SAFETY: the header says what it is and its size.
        unsafe { DisplayConfigSetDeviceInfo(&raw const state.header) == 0 }
    }
}

/// Before the program ends: the screen is as the user had it.
pub fn settle() {
    let last = LAST.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(last) = last {
        let _ = last.join();
    }
}

fn header<T>(
    r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE,
    adapter: LUID,
    id: u32,
) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type,
        size: size_of::<T>() as u32,
        adapterId: adapter,
        id,
    }
}

/// Screens that are on.
fn all() -> Vec<DISPLAYCONFIG_PATH_INFO> {
    let (mut paths, mut modes) = (0, 0);
    // SAFETY: both lists are as long as Windows asked for, and it says how much it wrote.
    unsafe {
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &raw mut paths, &raw mut modes)
            != ERROR_SUCCESS
        {
            return Vec::new();
        }
        let mut found = vec![DISPLAYCONFIG_PATH_INFO::default(); paths as usize];
        let mut sizes = vec![Default::default(); modes as usize];
        let read = QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &raw mut paths,
            found.as_mut_ptr(),
            &raw mut modes,
            sizes.as_mut_ptr(),
            None,
        );
        found.truncate(if read == ERROR_SUCCESS {
            paths as usize
        } else {
            0
        });
        found
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    /// Asks for the state a screen already has: Windows takes the message, and nothing blinks.
    #[test]
    fn windows_understands_what_we_read_and_write() {
        for path in all() {
            let screen = Screen {
                adapter: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            };
            if let Some(on) = screen.hdr() {
                assert!(screen.write(on));
                assert_eq!(screen.hdr(), Some(on));
            }
        }
    }
}
