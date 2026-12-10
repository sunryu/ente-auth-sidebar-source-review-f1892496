use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, MONITOR_DEFAULTTONULL,
            MonitorFromPoint, PAINTSTRUCT,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::WM_MOUSELEAVE, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{Result, w},
};

use crate::dock::{self, Side};

pub const REVEAL: u32 = WM_APP + 32;
pub const CLICK: usize = 1;
const ENTER_TIMER: usize = 1;
const IDLE: isize = 0;
const TRACKING: isize = 1;
const WAITING_FOR_LEAVE: isize = 2;
const STATE_SLOT: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX(0);
const DELAY_SLOT: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX(size_of::<isize>() as i32);
const SIDE_SLOT: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX((2 * size_of::<isize>()) as i32);

pub struct Edge(HWND);

impl Edge {
    pub fn new(owner: HWND, delay: u32) -> Result<Self> {
        // SAFETY: Create a private, initially hidden HWND on the resident window's UI thread.
        unsafe {
            let instance = GetModuleHandleW(None)?.into();
            let class = w!("EnteAuthSidebarEdge");
            RegisterClassW(&WNDCLASSW {
                hInstance: instance,
                lpszClassName: class,
                lpfnWndProc: Some(window_proc),
                cbWndExtra: (3 * size_of::<isize>()) as i32,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });
            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                class,
                w!("Ente Auth Sidebar Edge"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance),
                None,
            )?;
            let edge = Self(window);
            SetWindowLongPtrW(window, GWLP_USERDATA, owner.0 as isize);
            SetLayeredWindowAttributes(window, COLORREF(0), 68, LWA_ALPHA)?;
            SetWindowLongPtrW(window, DELAY_SLOT, delay as isize);
            Ok(edge)
        }
    }

    pub fn window(&self) -> HWND {
        self.0
    }

    pub fn position(window: HWND, area: RECT, side: Side, dpi: u32, width: u32) -> Result<()> {
        let target = side.strip(area, dock::scale(width as i32, dpi));
        // SAFETY: This changes only the private trigger HWND.
        unsafe {
            let mut current = RECT::default();
            GetWindowRect(window, &mut current)?;
            if current == target && GetWindowLongPtrW(window, SIDE_SLOT) == side as isize {
                return Ok(());
            }
            let _ = KillTimer(Some(window), ENTER_TIMER);
            let _ = track(window, TME_CANCEL | TME_LEAVE);
            SetWindowLongPtrW(window, STATE_SLOT, IDLE);
            SetWindowLongPtrW(window, SIDE_SLOT, side as isize);
            SetWindowPos(
                window,
                Some(HWND_TOPMOST),
                target.left,
                target.top,
                dock::width(target),
                dock::height(target),
                SWP_NOACTIVATE,
            )?;
            if IsWindowVisible(window).as_bool() && pointer(window).is_some() {
                arm_hover(window);
            }
            Ok(())
        }
    }

    pub fn set_delay(window: HWND, delay: u32) {
        // SAFETY: This resets only the trigger window's timer and delay slot on its UI thread.
        unsafe {
            SetWindowLongPtrW(window, DELAY_SLOT, delay as isize);
            if GetWindowLongPtrW(window, STATE_SLOT) == TRACKING {
                let _ = KillTimer(Some(window), ENTER_TIMER);
                SetWindowLongPtrW(window, STATE_SLOT, IDLE);
                if pointer(window).is_some() {
                    arm_hover(window);
                }
            }
        }
    }

    pub fn show(window: HWND, visible: bool) {
        // SAFETY: The owner calls this on the UI thread with its live trigger HWND.
        unsafe {
            if IsWindowVisible(window).as_bool() == visible {
                return;
            }
            let _ = KillTimer(Some(window), ENTER_TIMER);
            SetWindowLongPtrW(window, STATE_SLOT, IDLE);
            if visible {
                let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                // An explicit hide must not reopen under a stationary pointer.
                if pointer(window).is_some() && track_leave(window) {
                    SetWindowLongPtrW(window, STATE_SLOT, WAITING_FOR_LEAVE);
                }
            } else {
                let _ = track(window, TME_CANCEL | TME_LEAVE);
                let _ = ShowWindow(window, SW_HIDE);
            }
        }
    }

    pub fn hovered(window: HWND) -> bool {
        let Some((point, bounds)) = pointer(window) else {
            return false;
        };
        // SAFETY: These queries use screen coordinates and do not modify monitor state.
        unsafe {
            let side = Side::from_index(GetWindowLongPtrW(window, SIDE_SLOT));
            let next = MonitorFromPoint(side.outside(bounds, point), MONITOR_DEFAULTTONULL);
            let current = MonitorFromPoint(point, MONITOR_DEFAULTTONULL);
            next.is_invalid() || next == current
        }
    }
}

impl Drop for Edge {
    fn drop(&mut self) {
        // SAFETY: This instance owns the trigger HWND.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

fn pointer(window: HWND) -> Option<(POINT, RECT)> {
    let mut point = POINT::default();
    let mut bounds = RECT::default();
    // SAFETY: Both structures are writable and the trigger is owned by this thread.
    unsafe {
        GetCursorPos(&mut point).ok()?;
        GetWindowRect(window, &mut bounds).ok()?;
        (WindowFromPoint(point) == window).then_some((point, bounds))
    }
}

fn track(window: HWND, flags: TRACKMOUSEEVENT_FLAGS) -> bool {
    // SAFETY: Windows copies this structure and tracks the live trigger HWND.
    unsafe {
        TrackMouseEvent(&mut TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: flags,
            hwndTrack: window,
            dwHoverTime: 0,
        })
        .is_ok()
    }
}

fn track_leave(window: HWND) -> bool {
    track(window, TME_LEAVE)
}

fn arm_hover(window: HWND) {
    // SAFETY: This is called on the trigger's owner thread during pointer tracking.
    unsafe {
        if !track_leave(window) {
            return;
        }
        let delay = GetWindowLongPtrW(window, DELAY_SLOT) as u32;
        if delay == 0 {
            SetWindowLongPtrW(window, STATE_SLOT, TRACKING);
            if Edge::hovered(window) {
                notify_owner(window, 0);
            }
        } else if SetTimer(Some(window), ENTER_TIMER, delay, None) != 0 {
            SetWindowLongPtrW(window, STATE_SLOT, TRACKING);
        }
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Messages contain data for this HWND and originate on its owning thread.
    unsafe {
        match message {
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_MOUSEMOVE if GetWindowLongPtrW(window, STATE_SLOT) == IDLE => {
                arm_hover(window);
            }
            WM_MOUSELEAVE => {
                let _ = KillTimer(Some(window), ENTER_TIMER);
                SetWindowLongPtrW(window, STATE_SLOT, IDLE);
            }
            WM_TIMER if wparam.0 == ENTER_TIMER => {
                let _ = KillTimer(Some(window), ENTER_TIMER);
                if GetWindowLongPtrW(window, STATE_SLOT) == TRACKING && Edge::hovered(window) {
                    notify_owner(window, 0);
                }
            }
            WM_LBUTTONUP => notify_owner(window, CLICK),
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(window, &mut paint);
                let brush = CreateSolidBrush(COLORREF(0xF790A1));
                FillRect(dc, &paint.rcPaint, brush);
                let _ = DeleteObject(brush.into());
                let _ = EndPaint(window, &paint);
                return LRESULT(0);
            }
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
        LRESULT(0)
    }
}

fn notify_owner(window: HWND, action: usize) {
    // SAFETY: The parent HWND was stored during Edge::new and lives alongside the trigger.
    unsafe {
        let owner = HWND(GetWindowLongPtrW(window, GWLP_USERDATA) as *mut _);
        if !owner.is_invalid() {
            let _ = PostMessageW(Some(owner), REVEAL, WPARAM(action), LPARAM(0));
        }
    }
}
