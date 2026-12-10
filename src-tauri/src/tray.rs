use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION,
                NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

use crate::{hotkeys::Shortcut, language::Language};

pub const CALLBACK: u32 = WM_APP + 31;
const ICON_ID: u32 = 1;
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Toggle,
    Menu { x: i32, y: i32 },
}

pub struct Tray {
    data: NOTIFYICONDATAW,
    pub taskbar_created: u32,
    pub active: bool,
    version4: bool,
}

impl Tray {
    pub fn new(window: HWND) -> Self {
        // SAFETY: The shared icon is embedded as the application's standard icon resource.
        let icon = unsafe {
            GetModuleHandleW(None)
                .and_then(|module| LoadIconW(Some(module.into()), IDI_APPLICATION))
                .or_else(|_| LoadIconW(None, IDI_APPLICATION))
                .unwrap_or_default()
        };
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: ICON_ID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: CALLBACK,
            hIcon: icon,
            ..Default::default()
        };
        for (slot, code) in data
            .szTip
            .iter_mut()
            .zip("Ente Auth Sidebar".encode_utf16())
        {
            *slot = code;
        }
        // SAFETY: Explorer broadcasts this registered message to top-level windows after recreation.
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let mut tray = Self {
            data,
            taskbar_created,
            active: false,
            version4: false,
        };
        tray.install();
        tray
    }

    fn install(&mut self) {
        // SAFETY: The data contains the live callback HWND and shared icon for this app.
        unsafe {
            self.active = Shell_NotifyIconW(NIM_ADD, &self.data).as_bool();
            self.data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            self.version4 = self.active && Shell_NotifyIconW(NIM_SETVERSION, &self.data).as_bool();
        }
    }

    pub fn callback(&self, wparam: usize, lparam: isize) -> Option<Action> {
        if self.version4 {
            if ((lparam as u32) >> 16) != ICON_ID {
                return None;
            }
            let notification = lparam as u16 as u32;
            match notification {
                WM_LBUTTONUP | NIN_KEYSELECT => Some(Action::Toggle),
                WM_CONTEXTMENU => Some(Action::Menu {
                    x: wparam as u16 as i16 as i32,
                    y: (wparam >> 16) as u16 as i16 as i32,
                }),
                _ => None,
            }
        } else if wparam == ICON_ID as usize {
            match lparam as u32 {
                WM_LBUTTONUP => Some(Action::Toggle),
                WM_RBUTTONUP => Some(Action::Menu { x: -1, y: -1 }),
                _ => None,
            }
        } else {
            None
        }
    }

    #[cfg(debug_assertions)]
    pub fn test_activation(&self) -> (WPARAM, LPARAM) {
        if self.version4 {
            (WPARAM(0), LPARAM(((ICON_ID << 16) | WM_LBUTTONUP) as isize))
        } else {
            (WPARAM(ICON_ID as usize), LPARAM(WM_LBUTTONUP as isize))
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: Only the icon registered by this tray object is removed.
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &self.data) };
        }
    }
}

pub const TOGGLE: u32 = 241;
pub const RELOAD: u32 = 242;
pub const QUIT: u32 = 243;
pub const PIN: u32 = 244;
pub const AUTO_HIDE: u32 = 245;
pub const ANIMATION: u32 = 246;
pub const SETTINGS: u32 = 247;

pub struct MenuState {
    pub visible: bool,
    pub shortcuts: [Option<Shortcut>; 2],
    pub registered: [bool; 2],
    pub pinned: bool,
    pub auto_hide: bool,
    pub animated: bool,
}

pub fn popup(window: HWND, x: i32, y: i32, language: Language, state: MenuState) -> u32 {
    let zh = language == Language::SimplifiedChinese;
    let toggle = match (zh, state.visible) {
        (true, true) => "隐藏窗口",
        (true, false) => "显示窗口",
        (false, true) => "Hide window",
        (false, false) => "Show window",
    };
    let with_shortcut = |title: &str, index: usize| {
        HSTRING::from(match state.shortcuts[index] {
            Some(chord) if state.registered[index] => format!("{title}\t{}", chord.label()),
            Some(_) if zh => format!("{title}（快捷键不可用）"),
            Some(_) => format!("{title} (shortcut unavailable)"),
            None => title.to_owned(),
        })
    };
    // SAFETY: A private menu is used synchronously on its owner thread and released afterwards.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        let result = (|| -> windows::core::Result<u32> {
            AppendMenuW(menu, MF_STRING, TOGGLE as usize, &with_shortcut(toggle, 0))?;
            let pin = with_shortcut(if zh { "固定窗口" } else { "Pin window" }, 1);
            let checked = |value| if value { MF_CHECKED } else { MF_UNCHECKED };
            AppendMenuW(menu, MF_STRING | checked(state.pinned), PIN as usize, &pin)?;
            AppendMenuW(
                menu,
                MF_STRING | checked(state.auto_hide),
                AUTO_HIDE as usize,
                if zh {
                    w!("离开时自动收回")
                } else {
                    w!("Auto-hide when pointer leaves")
                },
            )?;
            AppendMenuW(
                menu,
                MF_STRING | checked(state.animated),
                ANIMATION as usize,
                if zh {
                    w!("滑动动画")
                } else {
                    w!("Slide animation")
                },
            )?;
            AppendMenuW(
                menu,
                MF_STRING,
                SETTINGS as usize,
                if zh {
                    w!("设置…")
                } else {
                    w!("Settings…")
                },
            )?;
            AppendMenuW(
                menu,
                MF_STRING,
                RELOAD as usize,
                if zh {
                    w!("重新加载网页")
                } else {
                    w!("Reload webpage")
                },
            )?;
            AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())?;
            AppendMenuW(
                menu,
                MF_STRING,
                QUIT as usize,
                if zh { w!("退出") } else { w!("Quit") },
            )?;
            let mut point = POINT { x, y };
            if x == -1 && y == -1 {
                GetCursorPos(&mut point)?;
            }
            let _ = SetForegroundWindow(window);
            let command = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                point.x,
                point.y,
                None,
                window,
                None,
            )
            .0 as u32;
            // Notify the owner after the menu closes so the next popup can be dismissed normally.
            let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
            Ok(command)
        })();
        let _ = DestroyMenu(menu);
        result.unwrap_or(0)
    }
}
