use serde::{Deserialize, Serialize};
use windows::{
    Win32::{
        Foundation::{E_FAIL, HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::{
            DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICEW, EnumDisplayDevicesW, EnumDisplayMonitors,
            GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW,
            MonitorFromPoint,
        },
        UI::WindowsAndMessaging::{
            EDD_GET_DEVICE_INTERFACE_NAME, GetCursorPos, MONITORINFOF_PRIMARY,
        },
    },
    core::{BOOL, Error, PCWSTR, Result},
};

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", content = "id", rename_all = "camelCase")]
pub enum Choice {
    #[default]
    Primary,
    Cursor,
    Specific(String),
}

impl Choice {
    pub fn valid(&self) -> bool {
        match self {
            Self::Primary | Self::Cursor => true,
            Self::Specific(id) => {
                id.len() <= 512
                    && !id.chars().any(char::is_control)
                    && ["monitor:", "display:"]
                        .iter()
                        .any(|prefix| id.strip_prefix(prefix).is_some_and(|tail| !tail.is_empty()))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    pub handle: HMONITOR,
    pub work: RECT,
}

impl Monitor {
    pub fn work_is_current(self) -> bool {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: This checks one cached monitor handle. A disconnected handle simply fails.
        unsafe { GetMonitorInfoW(self.handle, &mut info) }.as_bool() && info.rcWork == self.work
    }
}

pub struct Display {
    pub monitor: Monitor,
    option: DisplayOption,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayOption {
    pub id: String,
    pub name: String,
    pub number: String,
    pub primary: bool,
    pub width: i32,
    pub height: i32,
}

pub struct Displays {
    entries: Vec<Display>,
    pub active: Monitor,
}

impl Displays {
    pub fn new(choice: &Choice) -> Result<Self> {
        let entries = enumerate()?;
        let active = select(&entries, choice, cursor_monitor())
            .ok_or_else(|| Error::new(E_FAIL, "No active display work area is available."))?;
        Ok(Self { entries, active })
    }

    pub fn update(&mut self, choice: &Choice, follow_cursor: bool, refresh: bool) -> bool {
        if refresh
            && let Ok(entries) = enumerate()
            && !entries.is_empty()
        {
            self.entries = entries;
        }
        let preferred = if matches!(choice, Choice::Cursor) && follow_cursor {
            cursor_monitor()
        } else {
            self.active.handle
        };
        let Some(next) = select(&self.entries, choice, preferred) else {
            return false;
        };
        next != std::mem::replace(&mut self.active, next)
    }

    pub fn options(&self) -> Vec<DisplayOption> {
        self.entries
            .iter()
            .map(|display| display.option.clone())
            .collect()
    }

    pub fn active_id(&self) -> Option<String> {
        self.entries
            .iter()
            .find(|display| display.monitor.handle == self.active.handle)
            .map(|display| display.option.id.clone())
    }

    pub fn activate(&mut self, handle: HMONITOR) -> Option<String> {
        if let Ok(entries) = enumerate()
            && !entries.is_empty()
        {
            self.entries = entries;
        }
        let display = self
            .entries
            .iter()
            .find(|entry| entry.monitor.handle == handle)?;
        self.active = display.monitor;
        Some(display.option.id.clone())
    }

    #[cfg(debug_assertions)]
    pub fn another_monitor(&self) -> Option<Monitor> {
        self.entries
            .iter()
            .find(|entry| entry.monitor.handle != self.active.handle)
            .map(|entry| entry.monitor)
    }
}

pub fn drop_target(window: HWND, bounds: RECT) -> (HMONITOR, Option<POINT>) {
    let mut point = POINT::default();
    let monitor = monitor_handle(window);
    // SAFETY: Read the pointer and its current display without changing cursor position.
    unsafe {
        if GetCursorPos(&mut point).is_ok()
            && (bounds.left..bounds.right).contains(&point.x)
            && (bounds.top..bounds.bottom).contains(&point.y)
            && MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) == monitor
        {
            return (monitor, Some(point));
        }
    }
    (monitor, None)
}

fn select(entries: &[Display], choice: &Choice, preferred: HMONITOR) -> Option<Monitor> {
    let chosen = match choice {
        Choice::Primary => None,
        Choice::Cursor => entries
            .iter()
            .find(|display| display.monitor.handle == preferred),
        Choice::Specific(id) => entries.iter().find(|display| display.option.id == *id),
    };
    chosen
        .or_else(|| entries.iter().find(|display| display.option.primary))
        .or_else(|| entries.first())
        .map(|display| display.monitor)
}

pub fn cursor_monitor() -> HMONITOR {
    let mut point = POINT::default();
    // SAFETY: This reads only the desktop cursor position and its monitor handle.
    unsafe {
        if GetCursorPos(&mut point).is_ok() {
            MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST)
        } else {
            HMONITOR::default()
        }
    }
}

fn enumerate() -> Result<Vec<Display>> {
    let mut entries: Vec<Display> = Vec::new();
    // SAFETY: Win32 calls collect synchronously with the writable vector pointer provided here.
    let completed = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM((&mut entries as *mut Vec<Display>) as isize),
        )
    };
    if !completed.as_bool() {
        return Err(Error::from_thread());
    }
    entries.sort_by(|a, b| {
        b.option
            .primary
            .cmp(&a.option.primary)
            .then_with(|| a.option.number.cmp(&b.option.number))
    });
    Ok(entries)
}

unsafe extern "system" fn collect(
    handle: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    context: LPARAM,
) -> BOOL {
    // SAFETY: EnumDisplayMonitors supplies this handle and the pointer passed to enumerate.
    unsafe {
        if let Some(display) = describe(handle) {
            (*(context.0 as *mut Vec<Display>)).push(display);
        }
    }
    true.into()
}

fn describe(handle: HMONITOR) -> Option<Display> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: The larger structure starts with MONITORINFO and advertises its full size.
    if !unsafe { GetMonitorInfoW(handle, &mut info.monitorInfo) }.as_bool() {
        return None;
    }
    let work = info.monitorInfo.rcWork;
    let screen = info.monitorInfo.rcMonitor;
    if work.left >= work.right || work.top >= work.bottom {
        return None;
    }
    let source = wide_text(&info.szDevice);
    let monitor = active_device(&info.szDevice).unwrap_or_default();
    let interface = wide_text(&monitor.DeviceID);
    let id = if !interface.is_empty() {
        format!("monitor:{}", interface.to_ascii_lowercase())
    } else {
        format!("display:{}", source.to_ascii_lowercase())
    };
    let name = wide_text(&monitor.DeviceString);
    let number = source
        .strip_prefix(r"\\.\DISPLAY")
        .unwrap_or(&source)
        .to_owned();
    Some(Display {
        monitor: Monitor { handle, work },
        option: DisplayOption {
            id,
            name,
            number,
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            width: screen.right - screen.left,
            height: screen.bottom - screen.top,
        },
    })
}

fn active_device(source: &[u16; 32]) -> Option<DISPLAY_DEVICEW> {
    for index in 0.. {
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: GetMonitorInfoW supplied this NUL-terminated GDI source name.
        if !unsafe {
            EnumDisplayDevicesW(
                PCWSTR(source.as_ptr()),
                index,
                &mut device,
                EDD_GET_DEVICE_INTERFACE_NAME,
            )
        }
        .as_bool()
        {
            return None;
        }
        if device.StateFlags.contains(DISPLAY_DEVICE_ACTIVE) {
            return Some(device);
        }
    }
    None
}

fn wide_text(buffer: &[u16]) -> String {
    let end = buffer
        .iter()
        .position(|&character| character == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

pub fn monitor_handle(window: HWND) -> HMONITOR {
    // SAFETY: This reads the monitor associated with the specified live window.
    unsafe { windows::Win32::Graphics::Gdi::MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(handle: usize, id: &str, primary: bool, left: i32) -> Display {
        Display {
            monitor: Monitor {
                handle: HMONITOR(handle as *mut _),
                work: RECT {
                    left,
                    top: 0,
                    right: left + 1200,
                    bottom: 800,
                },
            },
            option: DisplayOption {
                id: id.into(),
                name: String::new(),
                number: handle.to_string(),
                primary,
                width: 1200,
                height: 800,
            },
        }
    }

    #[test]
    fn selection_recovers_the_same_monitor_after_disconnect_and_reconnect() {
        let choice = Choice::Specific("monitor:secondary".into());
        let before = [
            screen(1, "monitor:main", true, 0),
            screen(2, "monitor:secondary", false, -1200),
        ];
        let disconnected = [screen(1, "monitor:main", true, 0)];
        let reconnected = [
            screen(3, "monitor:secondary", false, 1200),
            screen(1, "monitor:main", true, 0),
        ];
        let cursor = before[0].monitor.handle;
        assert_eq!(select(&before, &choice, cursor), Some(before[1].monitor));
        assert_eq!(
            select(&disconnected, &choice, cursor),
            Some(disconnected[0].monitor)
        );
        assert_eq!(
            select(&reconnected, &choice, cursor),
            Some(reconnected[0].monitor)
        );
    }

    #[test]
    fn cursor_mode_honors_current_monitor_and_handles_missing_monitors() {
        let displays = [
            screen(1, "monitor:main", true, 0),
            screen(2, "monitor:other", false, -1200),
        ];
        assert_eq!(
            select(&displays, &Choice::Cursor, displays[1].monitor.handle),
            Some(displays[1].monitor)
        );
        assert_eq!(
            select(&displays[..1], &Choice::Cursor, displays[1].monitor.handle),
            Some(displays[0].monitor)
        );
        assert_eq!(
            select(&displays, &Choice::Primary, displays[1].monitor.handle),
            Some(displays[0].monitor)
        );
    }
}
