use std::{
    cell::RefCell,
    fs,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    Win32::{
        Foundation::{E_FAIL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{COLOR_WINDOW, GetSysColorBrush, HMONITOR, InvalidateRect},
        System::{
            LibraryLoader::GetModuleHandleW,
            RemoteDesktop::{
                NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
                WTSUnRegisterSessionNotification,
            },
        },
        UI::{
            Controls::DRAWITEMSTRUCT,
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
            Shell::ShellExecuteW,
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, Error, HSTRING, Interface, PCWSTR, PWSTR, Result, w},
};

use crate::language::{Language, Preferences};
use crate::native_ui::{
    self, CHROME_TAB, Controls, HIDE_BUTTON, LANGUAGE_BUTTON, LockView, PASSWORD_BUTTON,
    TOOLBAR_HEIGHT, UNLOCK_BUTTON,
};
use crate::navigation::{Destination, ENTE_URL, allowed_frame, classify};
use crate::passwords::{
    self, Gate, Permit, Preference, Profile, Verification, VerificationOperation,
};
use crate::{
    display::{self, Choice, Displays},
    dock::{self, Dock, Side},
    edge::{self, Edge},
    hotkeys::{self, Hotkeys},
    instance::{self, Claim, Instance},
    interaction::{Request, Sidebar},
    preferences::{SidebarSettings, Store},
    settings::{self, Snapshot},
    tray::{self, Tray},
    webview_security,
};

const TITLE: PCWSTR = w!("Ente Auth Sidebar");
const CLASS_NAME: PCWSTR = w!("EnteAuthSidebarNativeWindow");
const CLIENT_WIDTH: i32 = 400;
const CLIENT_HEIGHT: i32 = 650;
const STARTUP_FAILED: u32 = WM_APP + 1;
const MENU_ENGLISH: u32 = 101;
const MENU_CHINESE: u32 = 102;
const MENU_REMEMBER: u32 = 103;
const MENU_UNLOCK: u32 = 104;
const MENU_LOCK: u32 = 105;
const SLIDE_TIMER: usize = 301;
const POINTER_TIMER: usize = 302;
const DISPLAY_TIMER: usize = 303;
const CURSOR_MONITOR_TIMER: usize = 304;
const REFRESH_DISPLAYS: u32 = WM_APP + 33;
const FINISH_DRAG: u32 = WM_APP + 34;
const FRAME_MS: u32 = 16;
const POINTER_MS: u32 = 100;
const DISPLAY_MS: u32 = 1250;
const CURSOR_MONITOR_MS: u32 = 200;
const DISPLAY_RESCAN: Duration = Duration::from_secs(15);

#[derive(Clone, Copy)]
enum Page {
    Ente,
    #[cfg(feature = "benchmark")]
    Benchmark,
    #[cfg(debug_assertions)]
    IsolationProbe(Language),
}

struct SiteSettings {
    language: Preferences,
    remember: Preference,
}

struct Residence {
    instance: Instance,
    dock: Dock,
    edge_enabled: bool,
    portable: bool,
    preferences: Store,
}

struct Chrome {
    controls: Controls,
    menu: HMENU,
}

impl Drop for Chrome {
    fn drop(&mut self) {
        // SAFETY: The detached root owns both submenus and is released on the UI thread.
        let _ = unsafe { DestroyMenu(self.menu) };
    }
}

struct Host {
    window: HWND,
    app: AppHandle,
    controller: Option<ICoreWebView2Controller>,
    browser_started: bool,
    verification: Option<VerificationOperation>,
    page: Page,
    settings: Option<SiteSettings>,
    chrome: Option<Chrome>,
    profile: PathBuf,
    web_language: Language,
    gate: Gate,
    session_notifications: bool,
    unlock_feedback: Option<LockView>,
    resident: Option<Resident>,
}

struct Resident {
    tray: Tray,
    hotkeys: Hotkeys,
    preferences: Store,
    dock: Dock,
    displays: Displays,
    last_display_scan: Instant,
    dpi: u32,
    expanded: RECT,
    edge: Option<Edge>,
    sidebar: Sidebar,
    slide_timer: bool,
    pointer_timer: bool,
    cursor_monitor_timer: bool,
    drag: Option<Drag>,
    in_menu: bool,
    portable: bool,
    _instance: Instance,
}

struct Drag {
    start: RECT,
    moving: bool,
}

impl Resident {
    fn new(window: HWND, residence: Residence) -> Result<Self> {
        let Residence {
            mut instance,
            dock,
            edge_enabled,
            portable,
            preferences,
        } = residence;
        let configured = &preferences.value;
        let displays = Displays::new(&configured.display)?;
        let expanded = dock::place(window, dock.geometry(), displays.active.work)?;
        let dpi = dock::window_dpi(window);
        instance.watch(window)?;
        let side = dock.geometry().side();
        let edge = edge_enabled
            .then(|| {
                let edge = Edge::new(window, configured.enter_delay)?;
                if let Some(side) = side {
                    Edge::position(
                        edge.window(),
                        displays.active.work,
                        side,
                        dpi,
                        configured.edge_width,
                    )?;
                }
                Ok::<_, Error>(edge)
            })
            .and_then(|result| {
                result
                    .inspect_err(|error| eprintln!("Couldn't create the edge trigger: {error}"))
                    .ok()
            });
        let sidebar = Sidebar::new(edge.is_none() || side.is_none(), configured.behavior);
        Ok(Self {
            tray: Tray::new(window),
            hotkeys: Hotkeys::new(window, configured.shortcuts),
            preferences,
            dock,
            displays,
            last_display_scan: Instant::now(),
            dpi,
            expanded,
            sidebar,
            edge,
            slide_timer: false,
            pointer_timer: false,
            cursor_monitor_timer: false,
            drag: None,
            in_menu: false,
            portable,
            _instance: instance,
        })
    }
}

impl Host {
    fn can_unlock(&self) -> bool {
        self.gate.can_request()
            && self
                .settings
                .as_ref()
                .is_some_and(|settings| settings.remember.enabled())
    }

    fn lock_view(&self) -> Option<LockView> {
        if self.controller.is_some() {
            return None;
        }
        Some(if self.can_unlock() {
            self.unlock_feedback.unwrap_or(LockView::Ready)
        } else if self.gate.can_request() {
            LockView::Restart
        } else if self.gate.is_locked() {
            LockView::Verifying
        } else {
            LockView::Opening
        })
    }
}

thread_local! {
    // Kept on the STA that owns the window, COM controller and all callbacks.
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

pub fn open_site(app: AppHandle) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let executable = std::env::current_exe()?;
    let app_directory = crate::app_data::app_directory(&executable)?;
    let is_portable = crate::app_data::is_portable(&executable)?;
    let portable = is_portable
        .then(|| crate::app_data::directory(app_directory, None))
        .transpose()?;
    let Claim::Primary(instance) = Instance::claim(&app.config().identifier, portable.as_deref())?
    else {
        app.exit(0);
        return Ok(());
    };
    check_runtime()?;
    let app_data = match portable {
        Some(directory) => directory,
        None if tauri::utils::platform::bundle_type()
            == Some(tauri::utils::config::BundleType::Msi) =>
        {
            let profile = app.path().app_local_data_dir()?;
            let previous = app
                .path()
                .local_data_dir()?
                .join(app.package_info().name.as_str())
                .join("Data");
            let legacy = if previous.is_dir() {
                &previous
            } else {
                &profile
            };
            crate::app_data::directory(&profile, Some(legacy))?
        }
        None => {
            let legacy = app.path().app_local_data_dir().ok();
            crate::app_data::directory(app_directory, legacy.as_deref())?
        }
    };
    let settings = SiteSettings {
        language: Preferences::load(app_data.join("web-language.txt")),
        remember: Preference::load(app_data.join("remember-password"))?,
    };
    let profile = if settings.remember.enabled() {
        Profile::Protected
    } else {
        Profile::Regular
    };
    open(
        app,
        app_data.join("WebView2").join(profile.directory()),
        Page::Ente,
        Some(settings),
        Some(Residence {
            instance,
            dock: Dock::load(app_data.join("window-geometry.txt")),
            edge_enabled: true,
            portable: is_portable,
            preferences: Store::load(app_data.join("sidebar-settings.json")),
        }),
    )?;
    Ok(())
}

fn check_runtime() -> Result<()> {
    let mut version = PWSTR::null();
    // SAFETY: The loader fills a caller-owned pointer, released by take_pwstr.
    let detected =
        unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version) };
    if detected.is_err() || take_pwstr(version).is_empty() {
        return Err(Error::new(
            E_FAIL,
            "需要 Microsoft Edge WebView2 Evergreen Runtime。请安装后重试。\nInstall the Microsoft Edge WebView2 Evergreen Runtime and try again.",
        ));
    }
    Ok(())
}

#[cfg(debug_assertions)]
pub fn open_probe(app: AppHandle, profile: PathBuf, language: Language) -> Result<()> {
    open(app, profile, Page::IsolationProbe(language), None, None)
}

#[cfg(debug_assertions)]
pub fn open_ui_preview(
    app: AppHandle,
    language: Language,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let fixture = std::env::temp_dir().join(format!("ente-auth-ui-preview-{}", std::process::id()));
    let settings = locked_fixture(&fixture, language)?;
    open(
        app,
        fixture.join("unused-profile"),
        Page::IsolationProbe(language),
        Some(settings),
        None,
    )?;
    Ok(())
}

#[cfg(debug_assertions)]
fn locked_fixture(fixture: &Path, language: Language) -> std::io::Result<SiteSettings> {
    fs::create_dir_all(fixture)?;
    let mut remember = Preference::load(fixture.join("remember-password"))?;
    if !remember.enabled() {
        remember.toggle()?;
    }
    let mut preferences = Preferences::load(fixture.join("language.txt"));
    preferences.select(language)?;
    Ok(SiteSettings {
        language: preferences,
        remember,
    })
}

#[cfg(debug_assertions)]
pub fn open_settings_fixture(
    app: AppHandle,
    fixture: &Path,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let language = Language::SimplifiedChinese;
    let settings = locked_fixture(fixture, language)?;
    let namespace = format!(r"Local\ente-auth-settings-test-{}", std::process::id());
    let Claim::Primary(instance) = Instance::claim_named(&namespace)? else {
        return Err("settings smoke-test instance name in use".into());
    };
    open(
        app,
        fixture.join("unused-profile"),
        Page::IsolationProbe(language),
        Some(settings),
        Some(Residence {
            instance,
            dock: Dock::load(fixture.join("geometry.txt")),
            edge_enabled: true,
            portable: false,
            preferences: Store::load(fixture.join("sidebar-settings.json")),
        }),
    )?;
    Ok(())
}

#[cfg(debug_assertions)]
pub fn verify_settings_conflicts() -> std::result::Result<(), &'static str> {
    use crate::hotkeys::{Registration, Shortcut};

    let window = HOST
        .with_borrow(|host| host.as_ref().map(|host| host.window))
        .ok_or("missing host")?;
    let defaults = settings_snapshot()?;
    if defaults.registered != [true, true] {
        return Err("default shortcuts are unavailable in the probe session");
    }
    let occupied = Shortcut::control_alt(0x78);
    let added = Shortcut::control_alt(0x79);
    let _competing =
        Registration::register(window, occupied).ok_or("could not reserve fixture shortcut")?;
    let mut conflicting = defaults.preferences.clone();
    conflicting.shortcuts = [Some(added), Some(occupied)];
    if set_preferences(window, conflicting, Some(defaults.revision)) != Err("pin_conflict")
        || settings_snapshot()?.preferences != defaults.preferences
        || settings_snapshot()?.registered != [true, true]
    {
        return Err("a shortcut conflict changed the previous settings or registrations");
    }
    // The successful first registration in a rejected pair must have been released.
    drop(Registration::register(window, added).ok_or("staged registration was leaked")?);

    let mut swapped = defaults.preferences.clone();
    swapped.shortcuts.swap(0, 1);
    set_preferences(window, swapped, Some(defaults.revision))?;
    if resident_state(window, |resident| {
        resident.hotkeys.action(default_hotkey_id(hotkeys::TOGGLE))
    }) != Some(Some(hotkeys::PIN))
        || set_preferences(
            window,
            defaults.preferences.clone(),
            Some(defaults.revision),
        ) != Err("stale")
    {
        return Err("shortcut swap or stale revision guard failed");
    }
    set_preferences(window, defaults.preferences, None)?;
    open_settings(window);
    Ok(())
}

#[cfg(debug_assertions)]
pub fn verify_settings_effects(before_restart: bool) -> std::result::Result<(), &'static str> {
    use crate::{hotkeys::Shortcut, preferences::Behavior};

    let actual = settings_snapshot()?;
    let selected = actual
        .displays
        .get(1)
        .or_else(|| actual.displays.first())
        .ok_or("no attached display found")?;
    let expected = SidebarSettings {
        display: Choice::Specific(selected.id.clone()),
        edge_width: 14,
        enter_delay: 350,
        behavior: Behavior {
            pinned: true,
            auto_hide: false,
            animated: false,
            leave_delay: 800,
            animation_duration: 320,
        },
        shortcuts: [
            Some(Shortcut::control_alt(0x79)),
            Some(Shortcut::control_alt(b'P')),
        ],
    };
    if actual.preferences != expected
        || actual.registered != [true, true]
        || actual.active_display.as_ref() != Some(&selected.id)
    {
        return Err("preferences or shortcut registrations did not match the settings form");
    }
    let window = HOST
        .with_borrow(|host| host.as_ref().map(|host| host.window))
        .ok_or("missing host")?;
    let edge = resident_state(window, |resident| resident.edge.as_ref().map(Edge::window))
        .flatten()
        .ok_or("missing trigger")?;
    verify_monitor_bounds(window, edge)?;
    // SAFETY: The probe inspects and sends messages only to its locked synthetic windows.
    unsafe {
        if before_restart {
            SendMessageW(
                window,
                WM_HOTKEY,
                Some(WPARAM(default_hotkey_id(hotkeys::TOGGLE))),
                None,
            );
            if IsWindowVisible(window).as_bool() {
                return Err("the old shortcut still opens the sidebar");
            }
            SendMessageW(
                window,
                WM_HOTKEY,
                Some(WPARAM(Shortcut::control_alt(0x79).id())),
                None,
            );
        } else {
            request_presentation(window, true, Request::Hover);
        }
        if !IsWindowVisible(window).as_bool()
            || resident_state(window, |resident| {
                resident.pointer_timer || resident.slide_timer
            }) != Some(false)
        {
            return Err(
                "the configured shortcut, pin or animation state did not affect the sidebar",
            );
        }
    }
    if before_restart {
        verify_live_display_updates(window, edge, expected, actual.displays.len())?;
    }
    Ok(())
}

#[cfg(debug_assertions)]
fn verify_monitor_bounds(window: HWND, edge: HWND) -> std::result::Result<(), &'static str> {
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_PER_MONITOR_AWARE, GetAwarenessFromDpiAwarenessContext,
        GetWindowDpiAwarenessContext,
    };

    let (target, expected) = resident_state(window, |resident| {
        let target = resident.displays.active;
        let dpi = dock::window_dpi(window);
        let work = target.work;
        let edge_width = dock::scale(resident.preferences.value.edge_width as i32, dpi)
            .min(work.right - work.left);
        (
            target,
            [
                resident.dock.geometry().in_work_area(work, dpi),
                RECT {
                    left: work.right - edge_width,
                    ..work
                },
            ],
        )
    })
    .ok_or("missing monitor fixture")?;
    // SAFETY: Check DPI awareness and precise placement of our own synthetic windows.
    unsafe {
        for (hwnd, expected) in [window, edge].into_iter().zip(expected) {
            let mut bounds = RECT::default();
            GetWindowRect(hwnd, &mut bounds).map_err(|_| "could not read dock bounds")?;
            if bounds != expected
                || display::monitor_handle(hwnd) != target.handle
                || GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(hwnd))
                    != DPI_AWARENESS_PER_MONITOR_AWARE
            {
                eprintln!("Dock mismatch: expected {expected:?}, actual {bounds:?}.");
                return Err("DPI awareness or placement did not match the target work area");
            }
        }
    }
    Ok(())
}

#[cfg(debug_assertions)]
fn verify_live_display_updates(
    window: HWND,
    edge: HWND,
    configured: SidebarSettings,
    monitor_count: usize,
) -> std::result::Result<(), &'static str> {
    let selected_dpi = dock::window_dpi(window);
    let work = resident_state(window, |resident| resident.displays.active.work)
        .ok_or("missing display")?;
    let _ = update_resident(window, |resident| {
        let work = &mut resident.displays.active.work;
        work.right -= 24;
        work.top += 18;
    });
    reposition(window);
    verify_monitor_bounds(window, edge)?;

    // Deliver a work-area notification to the fixture without modifying the real taskbar.
    let mut message = MSG::default();
    // SAFETY: All messages below target this probe's synthetic side panel.
    unsafe {
        SendMessageW(
            window,
            WM_SETTINGCHANGE,
            Some(WPARAM(SPI_SETWORKAREA.0 as usize)),
            None,
        );
        while PeekMessageW(
            &mut message,
            Some(window),
            REFRESH_DISPLAYS,
            REFRESH_DISPLAYS,
            PM_REMOVE,
        )
        .as_bool()
        {
            DispatchMessageW(&message);
        }
    }
    if resident_state(window, |resident| resident.displays.active.work) != Some(work) {
        return Err("work-area notification did not reconcile the target geometry");
    }
    verify_monitor_bounds(window, edge)?;
    let mut disconnected = configured.clone();
    disconnected.display = Choice::Specific("monitor:disconnected-fixture".into());
    set_preferences(window, disconnected.clone(), None)?;
    let fallback = settings_snapshot()?;
    if fallback.preferences.display != disconnected.display
        || fallback.active_display.as_ref()
            != fallback
                .displays
                .iter()
                .find(|item| item.primary)
                .map(|item| &item.id)
    {
        return Err(
            "missing monitor did not fall back to the primary without clearing the saved choice",
        );
    }
    verify_monitor_bounds(window, edge)?;
    let primary_dpi = dock::window_dpi(window);

    present(window, false);
    let mut follows_cursor = configured.clone();
    follows_cursor.display = Choice::Cursor;
    let cursor_before = display::cursor_monitor();
    set_preferences(window, follows_cursor, None)?;
    let cursor_after = display::cursor_monitor();
    if !cursor_before.is_invalid()
        && cursor_before == cursor_after
        && resident_state(window, |resident| resident.displays.active.handle) != Some(cursor_after)
    {
        return Err("cursor display mode did not select the monitor under the pointer");
    }
    verify_monitor_bounds(window, edge)?;

    set_preferences(window, configured, None)?;
    verify_monitor_bounds(window, edge)?;
    println!(
        "PASS: {monitor_count} active display(s), primary DPI {primary_dpi}, selected DPI {selected_dpi}, cursor mode, simulated work-area change and missing display fallback."
    );
    Ok(())
}

#[cfg(debug_assertions)]
pub fn verify_window_management(
    app: AppHandle,
    edge_enabled: bool,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let pid = std::process::id();
    let fixture = std::env::temp_dir().join(format!("ente-auth-window-test-{pid}"));
    let language = Language::English;
    let settings = locked_fixture(&fixture, language)?;
    let namespace = format!(r"Local\ente-auth-window-test-{pid}");
    let Claim::Primary(instance) = Instance::claim_named(&namespace)? else {
        return Err("smoke-test instance name in use".into());
    };
    let mut preferences = Store::load(fixture.join("sidebar-settings.json"));
    preferences.value.behavior.animated = edge_enabled;
    open(
        app,
        fixture.join("unused-profile"),
        Page::IsolationProbe(language),
        Some(settings),
        Some(Residence {
            instance,
            dock: Dock::load(fixture.join("geometry.txt")),
            edge_enabled,
            portable: false,
            preferences,
        }),
    )?;
    let (window, tray_active, hotkey_active, tray_activation, work) = HOST.with_borrow(|host| {
        let host = host.as_ref().expect("started synthetic window");
        let resident = host.resident.as_ref().expect("started resident shell");
        (
            host.window,
            resident.tray.active,
            resident.hotkeys.registered()[hotkeys::TOGGLE],
            resident.tray.test_activation(),
            resident.displays.active.work,
        )
    });
    if edge_enabled {
        verify_edge_interaction(window)?;
        verify_drag_placement(window, &fixture)?;
        verify_session_revocation(window)?;
        if fixture.join("unused-profile").exists() {
            return Err("the locked synthetic window opened its browser profile".into());
        }
        return Ok(());
    }
    // SAFETY: The synthetic test sends only application messages to the HWND it created.
    unsafe {
        let style = GetWindowLongPtrW(window, GWL_STYLE) as u32;
        let extended = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        let mut bounds = RECT::default();
        let mut client = RECT::default();
        GetWindowRect(window, &mut bounds)?;
        GetClientRect(window, &mut client)?;
        if style & WS_CAPTION.0 != 0
            || extended & (WS_EX_TOOLWINDOW | WS_EX_TOPMOST).0
                != (WS_EX_TOOLWINDOW | WS_EX_TOPMOST).0
            || client.right != bounds.right - bounds.left
            || client.bottom != bounds.bottom - bounds.top
        {
            return Err("window is not frameless, topmost and excluded from the taskbar".into());
        }
        if !dock::matches_right_edge(bounds, work) {
            return Err("window is outside the expected primary work area".into());
        }
        let hide_button = GetDlgItem(Some(window), HIDE_BUTTON as i32)?;
        let mut button_bounds = RECT::default();
        GetWindowRect(hide_button, &mut button_bounds)?;
        let hit = |x: i32, y: i32| {
            let point = ((y as u16 as usize) << 16) | x as u16 as usize;
            SendMessageW(window, WM_NCHITTEST, None, Some(LPARAM(point as isize))).0
        };
        if hit(
            (button_bounds.left + button_bounds.right) / 2,
            (button_bounds.top + button_bounds.bottom) / 2,
        ) != HTCLIENT as isize
            || hit(
                bounds.left + 2 * dock::resize_pixels(window),
                bounds.top + 2 * dock::resize_pixels(window),
            ) != HTCAPTION as isize
        {
            return Err(
                "toolbar controls and drag surface do not have independent hit targets".into(),
            );
        }
        let grip = dock::resize_pixels(window);
        let (min_width, _) = dock::min_pixels(window);
        if client.right > min_width + grip * 2 {
            SendMessageW(window, WM_ENTERSIZEMOVE, None, None);
            SetWindowPos(
                window,
                None,
                bounds.left + grip * 2,
                bounds.top,
                client.right - grip * 2,
                client.bottom,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
            SendMessageW(window, WM_EXITSIZEMOVE, None, None);
            dispatch_drop(window);
            let mut saved = RECT::default();
            GetWindowRect(window, &mut saved)?;
            if saved.left <= bounds.left
                || !dock::matches_right_edge(saved, work)
                || !fixture.join("geometry.txt").is_file()
            {
                return Err(
                    "resizing did not preserve the right edge and save the geometry".into(),
                );
            }
        }
        SendMessageW(
            window,
            WM_HOTKEY,
            Some(WPARAM(default_hotkey_id(hotkeys::TOGGLE))),
            None,
        );
        if IsWindowVisible(window).as_bool() {
            return Err("hotkey did not hide the synthetic window".into());
        }
        SendMessageW(window, instance::ACTIVATE_WINDOW, None, None);
        if !IsWindowVisible(window).as_bool() {
            return Err("instance activation did not restore the synthetic window".into());
        }
        SendMessageW(
            window,
            tray::CALLBACK,
            Some(tray_activation.0),
            Some(tray_activation.1),
        );
        if IsWindowVisible(window).as_bool() {
            return Err("tray activation did not hide the synthetic window".into());
        }
        SendMessageW(
            window,
            WM_HOTKEY,
            Some(WPARAM(default_hotkey_id(hotkeys::TOGGLE))),
            None,
        );
        if !IsWindowVisible(window).as_bool() {
            return Err("hotkey did not restore the synthetic window".into());
        }
        if tray_active {
            SendMessageW(window, WM_CLOSE, None, None);
            if IsWindowVisible(window).as_bool() || !IsWindow(Some(window)).as_bool() {
                return Err("close did not hide and keep the synthetic window alive".into());
            }
        }
    }
    if fixture.join("unused-profile").exists() {
        return Err("the locked synthetic window opened its browser profile".into());
    }
    println!(
        "PASS: frameless topmost right dock, show/hide, tray and instance dispatch; Explorer tray registration: {tray_active}; Ctrl+Alt+A registration: {hotkey_active}."
    );
    Ok(())
}

#[cfg(debug_assertions)]
fn dispatch_drop(window: HWND) {
    let mut message = MSG::default();
    // SAFETY: Dispatch only the probe's own queued placement message.
    unsafe {
        if PeekMessageW(
            &mut message,
            Some(window),
            FINISH_DRAG,
            FINISH_DRAG,
            PM_REMOVE,
        )
        .as_bool()
        {
            DispatchMessageW(&message);
        }
    }
}

#[cfg(debug_assertions)]
fn simulate_drop(window: HWND, mut bounds: RECT) {
    // SAFETY: The probe sends a drag gesture to its own window with a live RECT.
    unsafe {
        SendMessageW(window, WM_ENTERSIZEMOVE, None, None);
        SendMessageW(
            window,
            WM_MOVING,
            None,
            Some(LPARAM((&mut bounds as *mut RECT) as isize)),
        );
        move_window(window, bounds);
        SendMessageW(window, WM_EXITSIZEMOVE, None, None);
    }
    dispatch_drop(window);
}

#[cfg(debug_assertions)]
fn verify_drag_placement(
    window: HWND,
    fixture: &Path,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let (work, edge, mut settings) = resident_state(window, |resident| {
        (
            resident.displays.active.work,
            resident.edge.as_ref().map(Edge::window),
            resident.preferences.value.clone(),
        )
    })
    .ok_or("missing fixture window")?;
    let edge = edge.ok_or("missing fixture trigger")?;
    settings.behavior.pinned = true;
    settings.behavior.animated = false;
    set_preferences(window, settings, None)?;
    let middle = |area: RECT, width: i32, height: i32| {
        let width = width.min(dock::width(area));
        let height = height.min(dock::height(area));
        let left = area.left + (dock::width(area) - width) / 2;
        let top = area.top + (dock::height(area) - height) / 2;
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    };
    for side in [Side::Left, Side::Top, Side::Bottom, Side::Right] {
        present(window, true);
        let full = window_bounds(window).ok_or("missing expanded window")?;
        let centered = middle(work, dock::width(full), dock::height(full));
        let bounds = match side {
            Side::Left => RECT {
                left: work.left,
                right: work.left + dock::width(centered),
                ..centered
            },
            Side::Right => RECT {
                left: work.right - dock::width(centered),
                right: work.right,
                ..centered
            },
            Side::Top => RECT {
                top: work.top,
                bottom: work.top + dock::height(centered),
                ..centered
            },
            Side::Bottom => RECT {
                top: work.bottom - dock::height(centered),
                bottom: work.bottom,
                ..centered
            },
        };
        simulate_drop(window, bounds);
        let actual = resident_state(window, |resident| resident.dock.geometry().side()).flatten();
        let expected_strip = side.strip(work, dock::scale(6, dock::window_dpi(window)));
        // SAFETY: Check the visibility of this probe's own HWNDs only.
        if actual != Some(side)
            || unsafe { IsWindowVisible(window).as_bool() || !IsWindowVisible(edge).as_bool() }
            || window_bounds(edge) != Some(expected_strip)
        {
            return Err(format!(
                "dropping at the {side:?} edge did not snap and collapse correctly"
            )
            .into());
        }
        let start = Instant::now();
        let expanded = update_resident(window, |resident| {
            resident.sidebar.configure(
                crate::preferences::Behavior {
                    animated: true,
                    ..resident.preferences.value.behavior
                },
                start,
            );
            resident.sidebar.request(true, Request::Hover, start);
            resident.expanded
        })
        .ok_or("missing side animation fixture")?;
        let midpoint = start + Duration::from_millis(100);
        apply_presentation_at(window, false, midpoint);
        if window_bounds(window) != Some(dock::slide_bounds(expanded, Some(side), 0.5))
            || design_size(window) != Some((dock::width(expanded), dock::height(expanded)))
        {
            return Err(format!("the {side:?} motion changed the full child layout or cropped in the wrong direction").into());
        }
        let _ = update_resident(window, |resident| {
            resident
                .sidebar
                .configure(resident.preferences.value.behavior, midpoint)
        });
        apply_presentation(window, false);
    }

    let other = resident_state(window, |resident| resident.displays.another_monitor()).flatten();
    let area = other.map_or(work, |monitor| monitor.work);
    let full = window_bounds(window).ok_or("missing expanded fixture")?;
    let floating = middle(area, dock::width(full), dock::height(full));
    simulate_drop(window, floating);
    let saved = Dock::load(fixture.join("geometry.txt")).geometry();
    let (actual, watching, active) = resident_state(window, |resident| {
        (
            resident.dock.geometry(),
            resident.pointer_timer,
            resident.displays.active.handle,
        )
    })
    .ok_or("missing floating sidebar")?;
    if actual.side().is_some()
        || actual != saved
        || watching
        || other.is_some_and(|monitor| monitor.handle != active)
        || unsafe { !IsWindowVisible(window).as_bool() || IsWindowVisible(edge).as_bool() }
    {
        return Err(
            "the floating window did not preserve its placement, visibility, or display".into(),
        );
    }
    let floating_bounds = window_bounds(window);
    present(window, false);
    present(window, true);
    if floating_bounds != window_bounds(window) {
        return Err("the previously floating window lost its position after a manual hide".into());
    }
    if other.is_some()
        && !matches!(
            Store::load(fixture.join("sidebar-settings.json"))
                .value
                .display,
            Choice::Specific(_)
        )
    {
        return Err("the cross-screen drop did not persist the selected screen".into());
    }
    println!(
        "PASS: four native drag destinations, horizontal and vertical clips, free placement and saved location; cross-screen drop: {}.",
        other.is_some()
    );
    Ok(())
}

#[cfg(debug_assertions)]
fn verify_session_revocation(window: HWND) -> std::result::Result<(), &'static str> {
    for (message, event) in [
        (WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK),
        (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
    ] {
        let ticket = HOST
            .with_borrow_mut(|host| host.as_mut()?.gate.begin())
            .ok_or("missing synthetic consent request")?;
        present(window, true);
        // SAFETY: Notify only the locked fixture HWND. No Windows session state is changed.
        unsafe {
            SendMessageW(window, message, Some(WPARAM(event as usize)), None);
        }
        let rejected = HOST.with_borrow_mut(|host| {
            host.as_mut().is_some_and(|host| {
                !host.gate.finish(ticket, true)
                    && host.gate.permit().is_none()
                    && host.controller.is_none()
            })
        });
        // SAFETY: Query only the fixture window's visibility.
        if !rejected || unsafe { IsWindowVisible(window) }.as_bool() {
            return Err("the session or power event failed to hide the sidebar and revoke consent");
        }
    }
    println!(
        "PASS: session lock and resume hide the fixture and invalidate pending Hello consent."
    );
    Ok(())
}

fn open(
    app: AppHandle,
    profile: PathBuf,
    page: Page,
    settings: Option<SiteSettings>,
    residence: Option<Residence>,
) -> Result<()> {
    let language = settings
        .as_ref()
        .map(|settings| settings.language.language());
    let protected = settings
        .as_ref()
        .is_some_and(|settings| settings.remember.enabled());
    let web_language = match page {
        Page::Ente => language.unwrap_or_default(),
        #[cfg(feature = "benchmark")]
        Page::Benchmark => Language::English,
        #[cfg(debug_assertions)]
        Page::IsolationProbe(language) => language,
    };
    let (window, chrome) = create_window(settings.as_ref(), web_language, residence.is_some())?;
    let resident = match residence
        .map(|residence| Resident::new(window, residence))
        .transpose()
    {
        Ok(resident) => resident,
        Err(error) => {
            // SAFETY: No host owns this window yet.
            let _ = unsafe { DestroyWindow(window) };
            return Err(error);
        }
    };
    let session_notifications = if matches!(page, Page::Ente) {
        // SAFETY: The HWND belongs to this thread and is still live.
        match unsafe { WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION) } {
            Ok(()) => true,
            Err(error) if protected => {
                // SAFETY: A protected session may not run if revocation notifications are unavailable.
                let _ = unsafe { DestroyWindow(window) };
                return Err(error);
            }
            Err(_) => false,
        }
    } else {
        false
    };
    HOST.set(Some(Host {
        window,
        app,
        controller: None,
        browser_started: false,
        verification: None,
        page,
        settings,
        chrome,
        profile,
        web_language,
        gate: Gate::new(protected),
        session_notifications,
        unlock_feedback: None,
        resident,
    }));
    if is_docked(window) {
        // SAFETY: The window owns this timer. It reconciles work areas even when the shell has
        // not sent a broadcast, such as during an Explorer restart or dock transition.
        unsafe {
            SetTimer(Some(window), DISPLAY_TIMER, DISPLAY_MS, None);
        }
    }
    layout_chrome(window);
    apply_presentation(window, false);
    if protected {
        refresh_password_ui(window);
        // SAFETY: The native lock screen is ready. The protected profile is still unopened.
        if !is_docked(window) {
            let _ = unsafe { ShowWindow(window, SW_SHOW) };
        }
        return Ok(());
    }
    if is_docked(window) {
        return Ok(());
    }
    let result = start_webview(window);
    if result.is_err() {
        close();
    }
    result
}

fn start_webview(window: HWND) -> Result<()> {
    let launch = HOST.with_borrow_mut(|host| {
        let host = host
            .as_mut()
            .filter(|host| host.window == window && !host.browser_started)?;
        let permit = host.gate.permit()?;
        host.browser_started = true;
        Some((host.profile.clone(), host.page, host.web_language, permit))
    });
    let Some((profile, page, language, permit)) = launch else {
        return Ok(());
    };
    if !is_current(window, permit) {
        return Ok(());
    }
    webview_security::validate_loader().map_err(profile_error)?;
    let expected_profile = webview_security::prepare_folder(&profile).map_err(profile_error)?;
    let options: ICoreWebView2EnvironmentOptions = CoreWebView2EnvironmentOptions::default().into();
    // SAFETY: The options are created and used on this STA before the environment exists.
    unsafe {
        options.SetLanguage(&HSTRING::from(language.tag()))?;
        options.SetAllowSingleSignOnUsingOSPrimaryAccount(false)?;
    }
    let profile_utf16: Vec<u16> = profile.as_os_str().encode_wide().chain([0]).collect();
    let environment_ready = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |result, environment| {
            let ready = result.and_then(|()| {
                let environment = environment.ok_or_else(missing_webview)?;
                if !is_current(window, permit) {
                    return Ok(());
                }
                // SAFETY: The callback is on the STA and the parent window is still live.
                verify_profile(&environment, &expected_profile)?;
                unsafe { create_controller(&environment, window, page, permit) }
            });
            if let Err(error) = ready
                && is_current(window, permit)
            {
                startup_failed(window, &error);
            }
            Ok(())
        },
    ));

    // SAFETY: The profile points to a NUL-terminated UTF-16 path for the duration of the call.
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            PCWSTR(profile_utf16.as_ptr()),
            &options,
            &environment_ready,
        )
    }
}

fn profile_error(error: std::io::Error) -> Error {
    Error::new(E_FAIL, error.to_string())
}

fn verify_profile(environment: &ICoreWebView2Environment, expected: &Path) -> Result<()> {
    let mut actual = PWSTR::null();
    // SAFETY: This queries only the path of the environment on its STA, before any page loads.
    unsafe {
        environment
            .cast::<ICoreWebView2Environment7>()?
            .UserDataFolder(&mut actual)?;
    }
    let actual = PathBuf::from(take_pwstr(actual));
    if fs::canonicalize(actual).map_err(profile_error)? != expected {
        return Err(Error::new(
            E_FAIL,
            "WebView2 is using an unexpected profile folder.",
        ));
    }
    Ok(())
}

fn create_window(
    settings: Option<&SiteSettings>,
    language: Language,
    docked: bool,
) -> Result<(HWND, Option<Chrome>)> {
    // SAFETY: The window class points to a static name and callback. This runs once on the UI thread.
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: LoadIconW(Some(instance), IDI_APPLICATION)
                .or_else(|_| LoadIconW(None, IDI_APPLICATION))?,
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpfnWndProc: Some(window_proc),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(Error::from_thread());
        }

        let extended_style = if docked {
            WS_EX_TOOLWINDOW
        } else {
            WINDOW_EX_STYLE::default()
        };
        let style = if docked {
            WS_POPUP | WS_THICKFRAME | WS_SYSMENU
        } else {
            WS_OVERLAPPEDWINDOW
        };
        let window = CreateWindowExW(
            extended_style,
            CLASS_NAME,
            TITLE,
            style | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CLIENT_WIDTH,
            CLIENT_HEIGHT,
            None,
            None,
            Some(instance),
            None,
        )?;
        let result = (|| -> Result<_> {
            let chrome = if let Some(settings) = settings {
                Some(Chrome {
                    controls: Controls::new(window, language, docked)?,
                    menu: create_site_menu(settings)?,
                })
            } else {
                None
            };
            if !docked {
                size_initial_window(window, chrome.is_some())?;
            }
            Ok((window, chrome))
        })();
        if result.is_err() {
            let _ = DestroyWindow(window);
        }
        result
    }
}

unsafe fn size_initial_window(window: HWND, has_toolbar: bool) -> Result<()> {
    // SAFETY: The HWND was created on this thread. Both rectangles are initialized and writable.
    unsafe {
        let dpi = GetDpiForWindow(window).max(96);
        let mut size = RECT {
            right: CLIENT_WIDTH * dpi as i32 / 96,
            bottom: (CLIENT_HEIGHT + if has_toolbar { TOOLBAR_HEIGHT } else { 0 }) * dpi as i32
                / 96,
            ..Default::default()
        };
        AdjustWindowRectExForDpi(
            &mut size,
            WS_OVERLAPPEDWINDOW,
            false,
            WINDOW_EX_STYLE::default(),
            dpi,
        )?;
        SetWindowPos(
            window,
            None,
            0,
            0,
            size.right - size.left,
            size.bottom - size.top,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }
}

fn create_site_menu(settings: &SiteSettings) -> Result<HMENU> {
    // SAFETY: The detached menu is created and populated on the window's owning thread.
    unsafe {
        let menu = CreateMenu()?;
        let result = (|| {
            let languages = append_submenu(menu, w!("网页语言 / Language"))?;
            AppendMenuW(languages, MF_STRING, MENU_ENGLISH as usize, w!("English"))?;
            AppendMenuW(languages, MF_STRING, MENU_CHINESE as usize, w!("简体中文"))?;
            mark_language(languages, settings.language.language())?;

            let (remember_label, unlock_label, lock_label) = match settings.language.language() {
                Language::SimplifiedChinese => (
                    w!("记住并自动填充密码"),
                    w!("Windows Hello 解锁"),
                    w!("锁定"),
                ),
                Language::English => (
                    w!("Remember and autofill"),
                    w!("Unlock with Windows Hello"),
                    w!("Lock"),
                ),
            };
            let passwords = append_submenu(menu, w!("Passwords"))?;
            let checked = if settings.remember.enabled() {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
            AppendMenuW(
                passwords,
                MF_STRING | checked,
                MENU_REMEMBER as usize,
                remember_label,
            )?;
            AppendMenuW(passwords, MF_SEPARATOR, 0, PCWSTR::null())?;
            AppendMenuW(
                passwords,
                MF_STRING | MF_GRAYED,
                MENU_UNLOCK as usize,
                unlock_label,
            )?;
            AppendMenuW(
                passwords,
                MF_STRING | MF_GRAYED,
                MENU_LOCK as usize,
                lock_label,
            )?;
            Ok(menu)
        })();
        if result.is_err() {
            // DestroyMenu also releases any submenu attached to this root menu.
            let _ = DestroyMenu(menu);
        }
        result
    }
}

fn append_submenu(menu: HMENU, title: PCWSTR) -> Result<HMENU> {
    // SAFETY: The caller owns the root menu and the title is a valid UTF-16 string.
    unsafe {
        let submenu = CreatePopupMenu()?;
        if let Err(error) = AppendMenuW(menu, MF_POPUP, submenu.0 as usize, title) {
            let _ = DestroyMenu(submenu);
            return Err(error);
        }
        Ok(submenu)
    }
}

fn mark_language(menu: HMENU, language: Language) -> Result<()> {
    let checked = match language {
        Language::English => MENU_ENGLISH,
        Language::SimplifiedChinese => MENU_CHINESE,
    };
    // SAFETY: The caller provides the language submenu attached to this window or being built for it.
    unsafe { CheckMenuRadioItem(menu, MENU_ENGLISH, MENU_CHINESE, checked, MF_BYCOMMAND.0) }
}

fn select_language(window: HWND, language: Language) {
    let selection = HOST.with_borrow_mut(|host| {
        let host = host.as_mut().filter(|host| host.window == window)?;
        let menu = host.chrome.as_ref()?.menu;
        Some((host.settings.as_mut()?.language.select(language), menu))
    });
    // SAFETY: The window and menu are live on the current UI thread. No COM navigation callback is active.
    unsafe {
        let (message, kind) = match selection {
            Some((Ok(true), menu)) => {
                let _ = mark_language(GetSubMenu(menu, 0), language);
                match language {
                    Language::English => (
                        w!("Language saved. Restart Ente Auth Sidebar to apply it."),
                        MB_ICONINFORMATION,
                    ),
                    Language::SimplifiedChinese => (
                        w!("已保存网页语言。重新启动 Ente Auth Sidebar 后生效。"),
                        MB_ICONINFORMATION,
                    ),
                }
            }
            Some((Err(_), _)) => (
                w!("无法保存网页语言。 Couldn't save the web language."),
                MB_ICONERROR,
            ),
            _ => return,
        };
        let _ = MessageBoxW(Some(window), message, TITLE, MB_OK | kind);
    }
}

fn refresh_password_ui(window: HWND) {
    let status = HOST.with_borrow(|host| {
        let host = host.as_ref().filter(|host| host.window == window)?;
        let settings = host.settings.as_ref()?;
        Some((
            host.chrome.as_ref()?.menu,
            settings.remember.enabled(),
            host.can_unlock(),
            host.gate.can_lock(),
        ))
    });
    let Some((root, remember, can_unlock, can_lock)) = status else {
        return;
    };
    // SAFETY: These menus belong to the live native window on this thread.
    unsafe {
        let menu = GetSubMenu(root, 1);
        let checked = if remember { MF_CHECKED } else { MF_UNCHECKED };
        let _ = CheckMenuItem(menu, MENU_REMEMBER, (MF_BYCOMMAND | checked).0);
        let _ = EnableMenuItem(
            menu,
            MENU_UNLOCK,
            if can_unlock { MF_ENABLED } else { MF_GRAYED },
        );
        let _ = EnableMenuItem(
            menu,
            MENU_LOCK,
            if can_lock { MF_ENABLED } else { MF_GRAYED },
        );
    }
    layout_chrome(window);
}

fn layout_chrome(window: HWND) {
    if let Some((controls, _, lock)) = chrome_snapshot(window) {
        controls.layout(window, lock, design_size(window));
        // SAFETY: Invalidation only schedules paint on this live UI window.
        let _ = unsafe { InvalidateRect(Some(window), None, false) };
    }
}

fn chrome_snapshot(window: HWND) -> Option<(Controls, Language, Option<LockView>)> {
    HOST.with_borrow(|host| {
        let host = host.as_ref().filter(|host| host.window == window)?;
        Some((
            host.chrome.as_ref()?.controls,
            host.web_language,
            host.lock_view(),
        ))
    })
}

fn toggle_remember_password(window: HWND) {
    let result = HOST.with_borrow_mut(|host| {
        host.as_mut()
            .filter(|host| host.window == window)
            .and_then(|host| host.settings.as_mut())
            .map(|settings| settings.remember.toggle())
    });
    let (message, kind) = match result {
        Some(Ok(true)) => (
            w!(
                "重启后，在“密码”菜单中用 Windows Hello 解锁。首次使用请登录 Ente，并在 WebView2 提示时保存密码。\n\nRestart, unlock with Windows Hello from the Password menu, then sign in and save the password when prompted."
            ),
            MB_ICONINFORMATION,
        ),
        Some(Ok(false)) => {
            lock_site(window);
            (
                w!("重启后将使用普通配置文件。\nRestart to use the regular profile."),
                MB_ICONINFORMATION,
            )
        }
        Some(Err(_)) => (
            w!("无法保存密码设置。\nCouldn't save the password setting."),
            MB_ICONERROR,
        ),
        None => return,
    };
    refresh_password_ui(window);
    // SAFETY: This runs from a native menu action, outside any WebView2 callback.
    let _ = unsafe { MessageBoxW(Some(window), message, TITLE, MB_OK | kind) };
}

fn request_unlock(window: HWND) {
    // SAFETY: A native Hello prompt must belong to our visible parent window.
    if !unsafe { IsWindowVisible(window) }.as_bool() {
        return;
    }
    let request = HOST.with_borrow_mut(|host| {
        let host = host.as_mut().filter(|host| host.window == window)?;
        if !matches!(host.page, Page::Ente) || !host.can_unlock() {
            return None;
        }
        host.unlock_feedback = None;
        Some((host.gate.begin()?, host.app.clone()))
    });
    let Some((ticket, app)) = request else {
        return;
    };
    refresh_password_ui(window);
    let window_address = window.0 as usize;
    match passwords::request_verification(window, move |result| {
        let _ = app.run_on_main_thread(move || {
            complete_unlock(HWND(window_address as *mut _), ticket, result);
        });
    }) {
        Ok(operation) => {
            let mut pending = Some(operation);
            HOST.with_borrow_mut(|host| {
                if let Some(host) = host
                    .as_mut()
                    .filter(|host| host.window == window && host.gate.verifying(ticket))
                {
                    host.verification = pending.take();
                }
            });
            if let Some(operation) = pending {
                let _ = operation.Cancel();
            }
        }
        Err(_) => complete_unlock(window, ticket, Verification::Unavailable),
    }
}

fn complete_unlock(window: HWND, ticket: u64, result: Verification) {
    let result = if matches!(result, Verification::Verified) && !passwords::session_unlocked() {
        Verification::Unavailable
    } else {
        result
    };
    let verified = matches!(result, Verification::Verified);
    let accepted = HOST.with_borrow_mut(|host| {
        let Some(host) = host.as_mut().filter(|host| host.window == window) else {
            return false;
        };
        if !host.gate.finish(ticket, verified) {
            return false;
        }
        host.verification = None;
        host.unlock_feedback = match result {
            Verification::Unavailable => Some(LockView::Unavailable),
            Verification::Failed => Some(LockView::Failed),
            _ => None,
        };
        true
    });
    if !accepted {
        return;
    }
    refresh_password_ui(window);
    if verified {
        if let Err(error) = start_webview(window) {
            startup_failed(window, &error);
        }
    } else if let Some((controls, _, lock)) = chrome_snapshot(window) {
        controls.focus_first(lock);
    }
}

fn lock_site(window: HWND) {
    let locked = HOST.with_borrow_mut(|host| {
        let host = host.as_mut().filter(|host| host.window == window)?;
        host.unlock_feedback = None;
        if !host.gate.lock() {
            return None;
        }
        host.browser_started = false;
        Some((host.controller.take(), host.verification.take()))
    });
    let Some((controller, verification)) = locked else {
        return;
    };
    if let Some(operation) = verification {
        let _ = operation.Cancel();
    }
    if let Some(controller) = controller {
        // SAFETY: The grant was revoked before closing the controller on its STA.
        unsafe {
            let _ = controller.SetIsVisible(false);
            let _ = controller.Close();
        }
    }
    refresh_password_ui(window);
}

fn session_interrupted(window: HWND) {
    lock_site(window);
    if update_resident(window, |resident| {
        resident
            .sidebar
            .request(false, Request::Manual, Instant::now());
        resident.sidebar.finish_motion();
    })
    .is_some()
    {
        apply_presentation(window, false);
    }
}

unsafe fn create_controller(
    environment: &ICoreWebView2Environment,
    window: HWND,
    page: Page,
    permit: Permit,
) -> Result<()> {
    let controller_ready = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
        move |result, controller| {
            let ready = result.and_then(|()| {
                let controller = controller.ok_or_else(missing_webview)?;
                if !is_current(window, permit) {
                    // SAFETY: The controller is live on its STA, but its original grant is gone.
                    return unsafe { controller.Close() };
                }
                // SAFETY: The controller and its parent belong to the current STA.
                unsafe { initialize_controller(window, controller, page, permit) }
            });
            if let Err(error) = ready
                && is_current(window, permit)
            {
                startup_failed(window, &error);
            }
            Ok(())
        },
    ));
    // SAFETY: The environment is live on its STA and the HWND was checked before entry.
    unsafe { environment.CreateCoreWebView2Controller(window, &controller_ready) }
}

unsafe fn initialize_controller(
    window: HWND,
    controller: ICoreWebView2Controller,
    page: Page,
    permit: Permit,
) -> Result<()> {
    // SAFETY: These COM calls and the window bounds update occur on the controller's STA.
    unsafe {
        let webview = controller.CoreWebView2()?;
        let settings = webview.Settings()?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        controller
            .cast::<ICoreWebView2Controller4>()?
            .SetAllowExternalDrop(false)?;
        let autofill = settings.cast::<ICoreWebView2Settings4>()?;
        autofill.SetIsGeneralAutofillEnabled(false)?;
        autofill.SetIsPasswordAutosaveEnabled(permit.profile() == Profile::Protected)?;

        let mut token = 0;
        webview.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                    args.cast::<ICoreWebView2PermissionRequestedEventArgs3>()?
                        .SetSavesInProfile(false)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        let external = webview.cast::<ICoreWebView2_18>()?;
        external.add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        external.add_ServerCertificateErrorDetected(
            &ServerCertificateErrorDetectedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        external.add_BasicAuthenticationRequested(
            &BasicAuthenticationRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetCancel(true)?;
                    args.SetHandled(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;

        set_bounds(window, &controller)?;
        controller.SetIsVisible(false)?;
        let current = HOST.with_borrow_mut(|host| {
            let Some(host) = host
                .as_mut()
                .filter(|host| host.window == window && host.gate.permit() == Some(permit))
            else {
                return false;
            };
            host.controller = Some(controller.clone());
            true
        });
        if !current {
            return controller.Close();
        }

        match page {
            Page::Ente => {
                controller.add_MoveFocusRequested(
                    &MoveFocusRequestedEventHandler::create(Box::new(move |_, args| {
                        if let Some(args) = args {
                            let mut reason = COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC;
                            args.Reason(&mut reason)?;
                            if matches!(
                                reason,
                                COREWEBVIEW2_MOVE_FOCUS_REASON_NEXT
                                    | COREWEBVIEW2_MOVE_FOCUS_REASON_PREVIOUS
                            ) && let Some((controls, _, _)) = chrome_snapshot(window)
                            {
                                args.SetHandled(true)?;
                                controls.focus_from_page(
                                    reason == COREWEBVIEW2_MOVE_FOCUS_REASON_PREVIOUS,
                                );
                            }
                        }
                        Ok(())
                    })),
                    &mut token,
                )?;
                set_navigation_policy(window, &webview, page)?;
                if !is_current(window, permit) {
                    return Ok(());
                }
                webview.Navigate(&HSTRING::from(ENTE_URL))?;
                if !is_current(window, permit) {
                    return Ok(());
                }
                layout_chrome(window);
                controller.SetIsVisible(IsWindowVisible(window).as_bool())?;
            }
            #[cfg(debug_assertions)]
            Page::IsolationProbe(_) => {
                set_navigation_policy(window, &webview, page)?;
                crate::isolation::navigate_native_probe(&webview, &controller)?;
            }
            #[cfg(feature = "benchmark")]
            Page::Benchmark => {
                crate::benchmark::load_page(&webview)?;
                layout_chrome(window);
                controller.SetIsVisible(IsWindowVisible(window).as_bool())?;
            }
        }
        Ok(())
    }
}

fn allowed_probe_document(_page: Page, _uri: &str, _frame: bool) -> bool {
    #[cfg(debug_assertions)]
    if matches!(_page, Page::IsolationProbe(_)) {
        if _frame {
            return _uri == crate::isolation::FRAME_URL;
        }
        return _uri == crate::isolation::PAGE_URL
            || crate::isolation::allows_network_fixture(_uri);
    }
    false
}

fn set_navigation_policy(window: HWND, webview: &ICoreWebView2, page: Page) -> Result<()> {
    // SAFETY: Only the current STA accesses these WebView2 interfaces and event arguments.
    unsafe {
        let mut token = 0;
        webview.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut uri = PWSTR::null();
                let mut initiated = BOOL::default();
                let mut redirected = BOOL::default();
                // Fail closed if the runtime cannot supply the navigation details.
                args.SetCancel(true)?;
                args.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                if allowed_probe_document(page, &uri, false) {
                    return args.SetCancel(false);
                }
                args.IsUserInitiated(&mut initiated)?;
                args.IsRedirected(&mut redirected)?;
                match classify(&uri, initiated.as_bool(), redirected.as_bool()) {
                    Destination::Embedded => args.SetCancel(false)?,
                    Destination::Browser(url) if matches!(page, Page::Ente) => {
                        open_in_browser(window, url.as_str())
                    }
                    _ => {}
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    args.SetCancel(true)?;
                    let mut uri = PWSTR::null();
                    args.Uri(&mut uri)?;
                    let uri = take_pwstr(uri);
                    if allowed_frame(&uri) || allowed_probe_document(page, &uri, true) {
                        args.SetCancel(false)?;
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;

        webview.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                // No popup receives an implicit WebView or an unfiltered navigation context.
                args.SetHandled(true)?;
                let mut uri = PWSTR::null();
                let mut initiated = BOOL::default();
                args.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                args.IsUserInitiated(&mut initiated)?;
                if matches!(page, Page::Ente)
                    && let Destination::Browser(url) = classify(&uri, initiated.as_bool(), false)
                {
                    open_in_browser(window, url.as_str());
                }
                Ok(())
            })),
            &mut token,
        )?;
        Ok(())
    }
}

fn open_in_browser(window: HWND, url: &str) {
    // SAFETY: Only a previously parsed HTTPS URL is passed as the shell's document argument.
    unsafe {
        let result = ShellExecuteW(
            Some(window),
            w!("open"),
            &HSTRING::from(url),
            None,
            None,
            SW_SHOWNORMAL,
        );
        if result.0 as isize <= 32 {
            eprintln!("Couldn't open the default browser.");
        }
    }
}

fn missing_webview() -> Error {
    Error::new(
        E_FAIL,
        "Windows did not return a WebView2 controller or environment.",
    )
}

fn is_current(window: HWND, permit: Permit) -> bool {
    let current = HOST.with_borrow(|host| {
        host.as_ref()
            .is_some_and(|host| host.window == window && host.gate.permit() == Some(permit))
    });
    if current && permit.profile() == Profile::Protected && !passwords::session_unlocked() {
        lock_site(window);
        return false;
    }
    current
}

fn set_bounds(window: HWND, controller: &ICoreWebView2Controller) -> Result<()> {
    let mut bounds = RECT::default();
    // SAFETY: The window and controller belong to the current STA and bounds is writable.
    unsafe {
        GetClientRect(window, &mut bounds)?;
        if let Some((width, height)) = design_size(window) {
            bounds.right = width;
            bounds.bottom = height;
        }
        if chrome_snapshot(window).is_some() {
            bounds.top = native_ui::toolbar_pixels(window).min(bounds.bottom);
        }
        if is_docked(window) {
            let side = resident_state(window, |resident| resident.dock.geometry().side()).flatten();
            let grip = dock::resize_pixels(window);
            if side != Some(Side::Left) {
                bounds.left = grip.min(bounds.right);
            }
            if side != Some(Side::Right) {
                bounds.right = (bounds.right - grip).max(bounds.left);
            }
            if side != Some(Side::Bottom) {
                bounds.bottom = (bounds.bottom - grip).max(bounds.top);
            }
        }
        let mut previous = RECT::default();
        controller.Bounds(&mut previous)?;
        if previous != bounds {
            controller.SetBounds(bounds)?;
        }
        Ok(())
    }
}

fn startup_failed(window: HWND, error: &Error) {
    let state = HOST.with_borrow(|host| {
        host.as_ref()
            .filter(|host| host.window == window)
            .map(|host| (host.app.clone(), host.page))
    });
    if let Some((app, page)) = state {
        match page {
            Page::Ente => {
                // SAFETY: Post a native error message instead of entering a modal loop from COM.
                let posted = unsafe {
                    PostMessageW(
                        Some(window),
                        STARTUP_FAILED,
                        WPARAM(0),
                        LPARAM(error.code().0 as isize),
                    )
                };
                if posted.is_ok() {
                    return;
                }
            }
            #[cfg(debug_assertions)]
            Page::IsolationProbe(_) => {
                eprintln!("Couldn't start the native WebView2 probe: {error}")
            }
            #[cfg(feature = "benchmark")]
            Page::Benchmark => eprintln!("Couldn't start the benchmark WebView2: {error}"),
        }
        app.exit(1);
    }
}

pub fn show_startup_error(message: &str) {
    // SAFETY: Message and title are valid UTF-16 strings for the duration of the call.
    unsafe {
        let _ = MessageBoxW(None, &HSTRING::from(message), TITLE, MB_OK | MB_ICONERROR);
    }
}

fn disconnected_host() -> Option<Host> {
    let host = HOST.take()?;
    if let Some(operation) = &host.verification {
        let _ = operation.Cancel();
    }
    if host.session_notifications {
        // SAFETY: Balance the notification registered for the still-live HWND.
        let _ = unsafe { WTSUnRegisterSessionNotification(host.window) };
    }
    if let Some(controller) = &host.controller {
        // SAFETY: Tear down the WebView2 controller on its owning STA.
        let _ = unsafe { controller.Close() };
    }
    Some(host)
}

fn presentation_requested(window: HWND) -> bool {
    resident_state(window, |resident| resident.sidebar.target_visible()).unwrap_or(false)
}

fn is_docked(window: HWND) -> bool {
    // SAFETY: WS_POPUP is only used by this app for the resident frame, including during creation.
    unsafe { GetWindowLongPtrW(window, GWL_STYLE) as u32 & WS_POPUP.0 != 0 }
}

fn resident_state<T>(window: HWND, read: impl FnOnce(&Resident) -> T) -> Option<T> {
    HOST.with_borrow(|host| {
        let resident = host
            .as_ref()
            .filter(|host| host.window == window)?
            .resident
            .as_ref()?;
        Some(read(resident))
    })
}

fn update_resident<T>(window: HWND, update: impl FnOnce(&mut Resident) -> T) -> Option<T> {
    HOST.with_borrow_mut(|host| {
        let resident = host
            .as_mut()
            .filter(|host| host.window == window)?
            .resident
            .as_mut()?;
        Some(update(resident))
    })
}

fn design_size(window: HWND) -> Option<(i32, i32)> {
    resident_state(window, |resident| {
        let frame = resident.sidebar.frame(Instant::now());
        (frame.moving || !frame.visible).then_some((
            dock::width(resident.expanded),
            dock::height(resident.expanded),
        ))
    })
    .flatten()
}

fn reposition(window: HWND) {
    let Some((geometry, work, frame, edge, width)) = resident_state(window, |resident| {
        (
            resident.dock.geometry(),
            resident.displays.active.work,
            resident.sidebar.frame(Instant::now()),
            resident.edge.as_ref().map(Edge::window),
            resident.preferences.value.edge_width,
        )
    }) else {
        return;
    };
    // Moving the HWND to the selected screen makes its per-monitor DPI authoritative.
    // Use the current slide progress for both placements, including while switching screens.
    let fraction = if frame.visible { frame.fraction } else { 1.0 };
    let side = geometry.side();
    let initial = geometry.in_work_area(work, dock::window_dpi(window));
    let _ = update_resident(window, |resident| resident.expanded = initial);
    move_window(window, dock::slide_bounds(initial, side, fraction));
    let dpi = dock::window_dpi(window);
    let expanded = geometry.in_work_area(work, dpi);
    let _ = update_resident(window, |resident| {
        resident.dpi = dpi;
        resident.expanded = expanded;
    });
    if expanded != initial {
        move_window(window, dock::slide_bounds(expanded, side, fraction));
    }
    if let (Some(edge), Some(side)) = (edge, side) {
        let _ = Edge::position(edge, work, side, dpi, width);
    }
    layout_chrome(window);
    if let Some(controller) = window_controller(window) {
        let _ = set_bounds(window, &controller);
    }
}

enum DisplayUpdate {
    Topology,
    Poll,
    Dpi,
    Selection,
    Pointer,
}

fn update_display(window: HWND, update: DisplayUpdate) {
    let dpi = dock::window_dpi(window);
    let monitor = display::monitor_handle(window);
    let changed = update_resident(window, |resident| {
        if resident.drag.is_some() {
            return false;
        }
        let visible = resident.sidebar.frame(Instant::now()).visible;
        let follow = (!visible && resident.dock.geometry().side().is_some())
            || matches!(update, DisplayUpdate::Selection);
        let refresh = match update {
            DisplayUpdate::Pointer => false,
            DisplayUpdate::Poll => {
                !resident.displays.active.work_is_current()
                    || resident.last_display_scan.elapsed() >= DISPLAY_RESCAN
            }
            _ => true,
        };
        if refresh {
            resident.last_display_scan = Instant::now();
        }
        {
            resident
                .displays
                .update(&resident.preferences.value.display, follow, refresh)
                || dpi != resident.dpi
                || monitor != resident.displays.active.handle
        }
    });
    if changed == Some(true) {
        reposition(window);
    }
}

fn queue_display_refresh(window: HWND, dpi_changed: bool) {
    // SAFETY: Dispatch the update outside of synchronous Windows placement callbacks.
    unsafe {
        let _ = PostMessageW(
            Some(window),
            REFRESH_DISPLAYS,
            WPARAM(usize::from(dpi_changed)),
            LPARAM(0),
        );
    }
}

fn window_bounds(window: HWND) -> Option<RECT> {
    let mut bounds = RECT::default();
    // SAFETY: The application window is live and the output rectangle is writable.
    unsafe {
        GetWindowRect(window, &mut bounds).ok()?;
    }
    Some(bounds)
}

fn finish_drag(window: HWND) {
    let Some(drag) = update_resident(window, |resident| resident.drag.take()).flatten() else {
        return;
    };
    let Some(bounds) = window_bounds(window) else {
        return;
    };
    if bounds == drag.start || !presentation_requested(window) {
        update_display(window, DisplayUpdate::Topology);
        return;
    }
    if drag.moving {
        let (monitor, pointer) = display::drop_target(window, bounds);
        place_after_move(window, bounds, monitor, pointer);
    } else {
        let _ = update_resident(window, |resident| {
            let geometry = resident.dock.geometry().resized(
                bounds,
                resident.displays.active.work,
                dock::window_dpi(window),
            );
            if let Err(error) = resident.dock.save(geometry) {
                eprintln!("Couldn't save sidebar dimensions: {error}");
            }
        });
        update_display(window, DisplayUpdate::Topology);
        reposition(window);
    }
}

fn place_after_move(window: HWND, bounds: RECT, target: HMONITOR, pointer: Option<POINT>) {
    let side = update_resident(window, |resident| {
        let monitor_changed = resident.displays.active.handle != target;
        let id = resident.displays.activate(target)?;
        let geometry = resident.dock.geometry().moved(
            bounds,
            resident.displays.active.work,
            dock::window_dpi(window),
            pointer,
        );
        let side = geometry.side();
        let choice = &resident.preferences.value.display;
        let follows = matches!(choice, Choice::Cursor);
        if (follows && side.is_none()) || (!follows && monitor_changed) {
            let mut settings = resident.preferences.value.clone();
            settings.display = Choice::Specific(id);
            if let Err(error) = resident.preferences.save(settings.clone()) {
                // Honor the drop for this run even if the settings file is unavailable.
                resident.preferences.value = settings;
                resident.preferences.revision = resident.preferences.revision.wrapping_add(1);
                eprintln!("Couldn't save the sidebar display: {error}");
            }
        }
        if let Err(error) = resident.dock.save(geometry) {
            eprintln!("Couldn't save sidebar position: {error}");
        }
        resident.sidebar.placed();
        Some(side)
    })
    .flatten();
    reposition(window);
    if matches!(side, Some(Some(_))) {
        request_presentation(window, false, Request::Manual);
    } else {
        apply_presentation(window, false);
    }
}

fn present(window: HWND, visible: bool) {
    request_presentation(window, visible, Request::Manual);
}

fn request_presentation(window: HWND, visible: bool, reason: Request) {
    if visible
        && reason == Request::Manual
        && resident_state(window, |resident| {
            matches!(resident.preferences.value.display, Choice::Cursor)
                && resident.dock.geometry().side().is_some()
                && !resident.sidebar.frame(Instant::now()).visible
        }) == Some(true)
    {
        update_display(window, DisplayUpdate::Pointer);
    }
    let accepted = HOST.with_borrow_mut(|host| {
        let host = host.as_mut().filter(|host| host.window == window)?;
        if !visible && host.lock_view() == Some(LockView::Verifying) {
            return None;
        }
        let resident = host.resident.as_mut()?;
        resident.sidebar.request(visible, reason, Instant::now());
        if resident.dock.geometry().side().is_none() {
            resident.sidebar.finish_motion();
        }
        Some(())
    });
    if accepted.is_some() {
        apply_presentation(window, visible && reason == Request::Manual);
    }
}

fn toggle_sidebar_option(window: HWND, command: u32) {
    if let Some(mut next) = resident_state(window, |resident| resident.preferences.value.clone()) {
        match command {
            tray::PIN => next.behavior.pinned = !next.behavior.pinned,
            tray::AUTO_HIDE => next.behavior.auto_hide = !next.behavior.auto_hide,
            tray::ANIMATION => next.behavior.animated = !next.behavior.animated,
            _ => return,
        }
        if set_preferences(window, next, None).is_err() {
            let chinese = chrome_snapshot(window)
                .is_some_and(|(_, language, _)| language == Language::SimplifiedChinese);
            let message = if chinese {
                w!("无法保存设置。")
            } else {
                w!("Couldn't save settings.")
            };
            // SAFETY: This is a local native notification for the resident window.
            let _ = unsafe { MessageBoxW(Some(window), message, TITLE, MB_OK | MB_ICONERROR) };
        }
    }
}

fn set_preferences(
    window: HWND,
    next: SidebarSettings,
    revision: Option<u32>,
) -> std::result::Result<(), &'static str> {
    next.validate()?;
    let (previous, trigger) = update_resident(window, |resident| {
        if revision.is_some_and(|revision| revision != resident.preferences.revision) {
            return Err("stale");
        }
        let previous = resident.preferences.value.clone();
        if previous != next {
            let staged = resident
                .hotkeys
                .stage(window, previous.shortcuts, next.shortcuts)?;
            resident.preferences.save(next.clone()).map_err(|error| {
                eprintln!("Couldn't save sidebar settings: {error}");
                "write"
            })?;
            resident.hotkeys.commit(next.shortcuts, staged);
            resident.sidebar.configure(next.behavior, Instant::now());
        }
        Ok((previous, resident.edge.as_ref().map(Edge::window)))
    })
    .ok_or("unavailable")??;
    if previous.enter_delay != next.enter_delay
        && let Some(trigger) = trigger
    {
        Edge::set_delay(trigger, next.enter_delay);
    }
    if previous.display != next.display {
        update_display(window, DisplayUpdate::Selection);
    }
    if previous.edge_width != next.edge_width
        && let Some(trigger) = trigger
        && let Some((work, dpi, Some(side))) = resident_state(window, |resident| {
            (
                resident.displays.active.work,
                resident.dpi,
                resident.dock.geometry().side(),
            )
        })
    {
        let _ = Edge::position(trigger, work, side, dpi, next.edge_width);
    }
    if previous.behavior != next.behavior || previous.display != next.display {
        apply_presentation(window, false);
    }
    Ok(())
}

pub fn has_resident() -> bool {
    HOST.with_borrow(|host| host.as_ref().is_some_and(|host| host.resident.is_some()))
}

pub fn startup_product() -> Option<String> {
    HOST.with_borrow(|host| {
        let host = host.as_ref()?;
        (matches!(host.page, Page::Ente) && !host.resident.as_ref()?.portable).then(|| {
            host.app
                .config()
                .product_name
                .clone()
                .unwrap_or_else(|| host.app.package_info().name.clone())
        })
    })
}

pub fn settings_snapshot() -> std::result::Result<Snapshot, &'static str> {
    let mut snapshot = HOST
        .with_borrow(|host| {
            let host = host.as_ref()?;
            let resident = host.resident.as_ref()?;
            Some(Snapshot {
                preferences: resident.preferences.value.clone(),
                defaults: SidebarSettings::default(),
                revision: resident.preferences.revision,
                registered: resident.hotkeys.registered(),
                language: host.web_language.tag(),
                startup: None,
                displays: resident.displays.options(),
                active_display: resident.displays.active_id(),
            })
        })
        .ok_or("unavailable")?;
    if let Some(product) = startup_product() {
        snapshot.startup = crate::startup::enabled(&product).ok();
    }
    Ok(snapshot)
}

pub fn save_settings(
    next: SidebarSettings,
    revision: u32,
) -> std::result::Result<Snapshot, &'static str> {
    let window = HOST
        .with_borrow(|host| host.as_ref().map(|host| host.window))
        .ok_or("unavailable")?;
    set_preferences(window, next, Some(revision))?;
    settings_snapshot()
}

fn open_settings(window: HWND) {
    let target = HOST.with_borrow(|host| {
        let host = host.as_ref().filter(|host| host.window == window)?;
        let resident = host.resident.as_ref()?;
        Some((
            host.app.clone(),
            resident
                .preferences
                .directory()
                .join("WebView2")
                .join("settings"),
            host.web_language,
        ))
    });
    if let Some((app, profile, language)) = target {
        settings::show(app, profile, language);
    }
}

fn sync_timer(window: HWND, running: &mut bool, enabled: bool, id: usize, interval: u32) {
    if *running == enabled {
        return;
    }
    // SAFETY: The HWND owns these two timer IDs and the calls only alter the timer registration.
    unsafe {
        if enabled {
            *running = SetTimer(Some(window), id, interval, None) != 0;
        } else {
            let _ = KillTimer(Some(window), id);
            *running = false;
        }
    }
}

fn apply_presentation(window: HWND, activate: bool) {
    apply_presentation_at(window, activate, Instant::now());
}

fn apply_presentation_at(window: HWND, activate: bool, now: Instant) {
    let state = update_resident(window, |resident| {
        let side = resident.dock.geometry().side();
        resident.sidebar.advance(now);
        let moving = resident.sidebar.frame(now).moving;
        sync_timer(
            window,
            &mut resident.slide_timer,
            moving,
            SLIDE_TIMER,
            FRAME_MS,
        );
        if moving && !resident.slide_timer {
            resident.sidebar.finish_motion();
        }
        sync_timer(
            window,
            &mut resident.pointer_timer,
            side.is_some() && resident.sidebar.check_pointer(),
            POINTER_TIMER,
            POINTER_MS,
        );
        let frame = resident.sidebar.frame(now);
        sync_timer(
            window,
            &mut resident.cursor_monitor_timer,
            !frame.visible
                && side.is_some()
                && matches!(resident.preferences.value.display, Choice::Cursor),
            CURSOR_MONITOR_TIMER,
            CURSOR_MONITOR_MS,
        );
        (
            frame,
            resident.expanded,
            side,
            resident.edge.as_ref().map(Edge::window),
            resident.drag.is_some(),
        )
    });
    let Some((frame, expanded, side, edge, dragging)) = state else {
        return;
    };
    if (frame.visible || side.is_none())
        && let Some(edge) = edge
    {
        Edge::show(edge, false);
    }
    // SAFETY: The cloned controller and HWND belong to this STA. Hiding keeps the controller alive.
    unsafe {
        let was_visible = IsWindowVisible(window).as_bool();
        if frame.visible {
            if !dragging {
                move_window(window, dock::slide_bounds(expanded, side, frame.fraction));
            }
            if !was_visible {
                let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                if let Some(controller) = window_controller(window) {
                    let _ = controller.SetIsVisible(true);
                } else if let Err(error) = start_webview(window) {
                    startup_failed(window, &error);
                }
            }
            if activate {
                let _ = SetForegroundWindow(window);
            }
        } else if was_visible {
            if let Some(controller) = window_controller(window) {
                let _ = controller.SetIsVisible(false);
            }
            let _ = ShowWindow(window, SW_HIDE);
        }
    }
    if !frame.visible
        && side.is_some()
        && let Some(edge) = edge
    {
        Edge::show(edge, true);
    }
    #[cfg(feature = "benchmark")]
    if frame.visible {
        crate::benchmark::observe_frame(window, frame.moving);
    }
}

#[cfg(feature = "benchmark")]
pub fn open_benchmark(
    app: AppHandle,
    fixture: &Path,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let Claim::Primary(instance) = Instance::claim_named(&format!(
        r"Local\ente-auth-benchmark-{}",
        std::process::id()
    ))?
    else {
        return Err("benchmark instance already exists".into());
    };
    fs::create_dir_all(fixture)?;
    let mut preferences = Store::load(fixture.join("settings.json"));
    preferences.value.behavior.pinned = true;
    open(
        app,
        fixture.join("webview"),
        Page::Benchmark,
        Some(SiteSettings {
            language: Preferences::load(fixture.join("language.txt")),
            remember: Preference::load(fixture.join("remember-password"))?,
        }),
        Some(Residence {
            instance,
            dock: Dock::load(fixture.join("geometry.txt")),
            edge_enabled: true,
            portable: false,
            preferences,
        }),
    )?;
    Ok(())
}

#[cfg(feature = "benchmark")]
pub fn benchmark_click() -> Option<()> {
    let edge = HOST.with_borrow(|host| {
        let host = host
            .as_ref()
            .filter(|host| matches!(host.page, Page::Benchmark))?;
        Some(host.resident.as_ref()?.edge.as_ref()?.window())
    })?;
    // SAFETY: This sends a click to the benchmark's own synthetic trigger without moving the cursor.
    unsafe {
        SendMessageW(edge, WM_LBUTTONUP, None, None);
    }
    Some(())
}

#[cfg(feature = "benchmark")]
pub fn benchmark_hide() {
    let window = HOST.with_borrow(|host| {
        host.as_ref()
            .filter(|host| matches!(host.page, Page::Benchmark))
            .map(|host| host.window)
    });
    if let Some(window) = window {
        present(window, false);
    }
}

#[cfg(feature = "benchmark")]
pub fn benchmark_processes() -> Result<Vec<u32>> {
    let controller = HOST.with_borrow(|host| {
        host.as_ref()
            .filter(|host| matches!(host.page, Page::Benchmark))
            .and_then(|host| host.controller.clone())
    });
    let mut ids = vec![std::process::id()];
    if let Some(controller) = controller {
        // SAFETY: Read IDs from only our fixture's WebView2 environment on its STA.
        unsafe {
            let view = controller.CoreWebView2()?;
            let processes = view
                .cast::<ICoreWebView2_2>()?
                .Environment()?
                .cast::<ICoreWebView2Environment8>()?
                .GetProcessInfos()?;
            let mut count = 0;
            processes.Count(&mut count)?;
            for index in 0..count {
                let mut pid = 0;
                processes.GetValueAtIndex(index)?.ProcessId(&mut pid)?;
                if pid > 0 {
                    ids.push(pid as u32);
                }
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

fn move_window(window: HWND, target: RECT) {
    let mut current = RECT::default();
    // SAFETY: Move only this frame. The child layout remains at the expanded width and the HWND clips it.
    unsafe {
        if GetWindowRect(window, &mut current).is_ok() && current != target {
            // Programmatic frames can be narrower than the interactive resize minimum.
            let _ = SetWindowPos(
                window,
                None,
                target.left,
                target.top,
                dock::width(target),
                target.bottom - target.top,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSENDCHANGING,
            );
        }
    }
}

fn update_pointer(window: HWND) {
    let busy = HOST.with_borrow(|host| {
        let host = host.as_ref().filter(|host| host.window == window)?;
        let resident = host.resident.as_ref()?;
        (resident.dock.geometry().side().is_some() && resident.sidebar.check_pointer()).then(|| {
            resident.drag.is_some()
                || resident.in_menu
                || host.lock_view() == Some(LockView::Verifying)
        })
    });
    let Some(busy) = busy else {
        return;
    };
    let mut bounds = RECT::default();
    let mut point = POINT::default();
    // SAFETY: This checks only top-level cursor coordinates and native window geometry.
    let inside = unsafe {
        GetCursorPos(&mut point).is_ok()
            && GetWindowRect(window, &mut bounds).is_ok()
            && point.x >= bounds.left
            && point.x < bounds.right
            && point.y >= bounds.top
            && point.y < bounds.bottom
    };
    let busy = busy || (!inside && active_input(window));
    let changed = update_resident(window, |resident| {
        let visible = resident.sidebar.target_visible();
        resident.sidebar.pointer(inside, busy, Instant::now());
        visible != resident.sidebar.target_visible()
    });
    if changed == Some(true) {
        apply_presentation(window, false);
    }
}

fn active_input(window: HWND) -> bool {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: Only Win32 focus, capture and window ownership are queried. No browser data is inspected.
    unsafe {
        if GetGUIThreadInfo(0, &mut info).is_err() {
            return false;
        }
        let belongs = |candidate: HWND| {
            !candidate.is_invalid()
                && (candidate == window
                    || IsChild(window, candidate).as_bool()
                    || GetAncestor(candidate, GA_ROOTOWNER) == window)
        };
        let focus = info.hwndFocus;
        let web_focus = focus != window
            && belongs(focus)
            && !matches!(
                GetDlgCtrlID(focus) as u32,
                LANGUAGE_BUTTON | PASSWORD_BUTTON | UNLOCK_BUTTON | HIDE_BUTTON
            );
        web_focus
            || belongs(info.hwndCapture)
            || belongs(info.hwndMenuOwner)
            || (info.hwndActive != window && belongs(info.hwndActive))
    }
}

#[cfg(debug_assertions)]
fn verify_edge_interaction(window: HWND) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::time::Duration;

    let (edge, full, pin_hotkey, work) = resident_state(window, |resident| {
        (
            resident.edge.as_ref().map(Edge::window),
            resident.expanded,
            resident.hotkeys.registered()[hotkeys::PIN],
            resident.displays.active.work,
        )
    })
    .ok_or("missing synthetic resident")?;
    let edge = edge.ok_or("missing native edge window")?;
    let mut edge_bounds = RECT::default();
    let mut message = MSG::default();
    // SAFETY: These messages and geometry queries address only this probe's synthetic HWNDs.
    unsafe {
        GetWindowRect(edge, &mut edge_bounds)?;
        if IsWindowVisible(window).as_bool()
            || !IsWindowVisible(edge).as_bool()
            || edge_bounds.right != work.right
            || edge_bounds.top != work.top
            || edge_bounds.bottom != work.bottom
            || edge_bounds.right - edge_bounds.left != dock::scale(6, dock::window_dpi(window))
            || GetWindowLongPtrW(edge, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE.0 == 0
        {
            return Err(
                "collapsed startup did not expose only the independent right-edge trigger".into(),
            );
        }
        SendMessageW(edge, WM_LBUTTONUP, None, None);
        if !PeekMessageW(
            &mut message,
            Some(window),
            edge::REVEAL,
            edge::REVEAL,
            PM_REMOVE,
        )
        .as_bool()
        {
            return Err("clicking the trigger did not queue a reveal".into());
        }
        DispatchMessageW(&message);
        if !IsWindowVisible(window).as_bool() || IsWindowVisible(edge).as_bool() {
            return Err("the trigger click did not swap visibility with the sidebar".into());
        }

        let start = Instant::now();
        // Advance a deterministic frame through the same Win32 renderer the slide timer uses.
        let _ = update_resident(window, |resident| {
            resident.sidebar = Sidebar::new(false, resident.preferences.value.behavior);
            resident.sidebar.request(true, Request::Hover, start);
        });
        let middle = start + Duration::from_millis(100);
        apply_presentation_at(window, false, middle);
        let mut slide = RECT::default();
        GetWindowRect(window, &mut slide)?;
        if slide.right != full.right
            || slide.left <= full.left
            || slide.left >= slide.right - 1
            || design_size(window) != Some((dock::width(full), dock::height(full)))
        {
            return Err(format!(
                "animation layout mismatch: full {full:?}, rendered {slide:?}, child size {:?}",
                design_size(window)
            )
            .into());
        }
        let _ = update_resident(window, |resident| {
            resident.sidebar.request(false, Request::Manual, middle);
        });
        apply_presentation_at(window, false, middle);
        let mut reversal = RECT::default();
        GetWindowRect(window, &mut reversal)?;
        if slide != reversal {
            return Err("animation jumped when its direction changed".into());
        }
        apply_presentation_at(window, false, middle + Duration::from_millis(200));
        if IsWindowVisible(window).as_bool()
            || !IsWindowVisible(edge).as_bool()
            || resident_state(window, |resident| {
                resident.slide_timer || resident.pointer_timer
            }) != Some(false)
        {
            return Err(
                "retracting did not restore the trigger and stop both sidebar timers".into(),
            );
        }

        toggle_sidebar_option(window, tray::ANIMATION);
        request_presentation(window, true, Request::Hover);
        SendMessageW(
            window,
            WM_HOTKEY,
            Some(WPARAM(default_hotkey_id(hotkeys::PIN))),
            None,
        );
        let start = Instant::now();
        let check_leave = |resident: &mut Resident| {
            resident.sidebar.pointer(false, false, start);
            resident
                .sidebar
                .pointer(false, false, start + Duration::from_millis(500));
        };
        let _ = update_resident(window, check_leave);
        if !presentation_requested(window)
            || resident_state(window, |resident| {
                resident.preferences.value.behavior.pinned && !resident.pointer_timer
            }) != Some(true)
        {
            return Err("pinning did not suppress automatic retraction".into());
        }
        SendMessageW(
            window,
            WM_HOTKEY,
            Some(WPARAM(default_hotkey_id(hotkeys::PIN))),
            None,
        );
        let _ = update_resident(window, check_leave);
        apply_presentation(window, false);
        if presentation_requested(window) || IsWindowVisible(window).as_bool() {
            return Err("unpinning did not restore automatic retraction".into());
        }
    }
    println!(
        "PASS: native right-edge trigger, reveal dispatch, clipped/reversible slide, pinned leave and timer cleanup; Ctrl+Alt+P registration: {pin_hotkey}."
    );
    Ok(())
}

fn close_or_hide(window: HWND) -> bool {
    let status = HOST.with_borrow(|host| {
        let host = host.as_ref().filter(|host| host.window == window)?;
        let resident = host.resident.as_ref()?;
        Some((host.app.clone(), resident.tray.active))
    });
    let Some((app, has_tray)) = status else {
        return false;
    };
    if has_tray {
        present(window, false);
    } else {
        app.exit(0);
    }
    true
}

#[cfg(debug_assertions)]
fn default_hotkey_id(index: usize) -> usize {
    SidebarSettings::default().shortcuts[index]
        .expect("default hotkey")
        .id()
}

fn tray_notification(window: HWND, wparam: usize, lparam: isize) {
    let status = HOST.with_borrow(|host| {
        let host = host.as_ref().filter(|host| host.window == window)?;
        let resident = host.resident.as_ref()?;
        Some((
            resident.tray.callback(wparam, lparam)?,
            host.web_language,
            tray::MenuState {
                visible: resident.sidebar.target_visible(),
                shortcuts: resident.preferences.value.shortcuts,
                registered: resident.hotkeys.registered(),
                pinned: resident.preferences.value.behavior.pinned,
                auto_hide: resident.preferences.value.behavior.auto_hide,
                animated: resident.preferences.value.behavior.animated,
            },
        ))
    });
    let Some((action, language, state)) = status else {
        return;
    };
    match action {
        tray::Action::Toggle => present(window, !state.visible),
        tray::Action::Menu { x, y } => {
            let _ = update_resident(window, |resident| resident.in_menu = true);
            let command = tray::popup(window, x, y, language, state);
            let _ = update_resident(window, |resident| resident.in_menu = false);
            match command {
                tray::TOGGLE => present(window, !presentation_requested(window)),
                tray::PIN | tray::AUTO_HIDE | tray::ANIMATION => {
                    toggle_sidebar_option(window, command)
                }
                tray::SETTINGS => open_settings(window),
                tray::RELOAD => {
                    present(window, true);
                    if let Some(controller) = window_controller(window) {
                        // SAFETY: Only the existing authorized controller can reload its current page.
                        let _ = unsafe { controller.CoreWebView2().and_then(|view| view.Reload()) };
                    }
                }
                tray::QUIT => {
                    let app = HOST.with_borrow(|host| {
                        host.as_ref()
                            .filter(|host| host.window == window)
                            .map(|host| host.app.clone())
                    });
                    if let Some(app) = app {
                        app.exit(0);
                    }
                }
                _ => (),
            }
        }
    }
}

pub fn close() {
    if let Some(host) = disconnected_host() {
        // SAFETY: The window is still live on this thread and its state has been removed.
        let _ = unsafe { DestroyWindow(host.window) };
    }
    native_ui::release_canvas();
}

#[cfg(debug_assertions)]
pub fn native_probe_finished(passed: bool) {
    let app = HOST.with_borrow(|host| host.as_ref().map(|host| host.app.clone()));
    if let Some(app) = app {
        crate::isolation::native_finished(&app, passed);
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message >= 0xc000 && recreate_tray(window, message) {
        return LRESULT(0);
    }
    match message {
        WM_NCCALCSIZE if is_docked(window) => return LRESULT(0),
        WM_NCHITTEST if is_docked(window) => {
            let hit = if design_size(window).is_some()
                || chrome_snapshot(window)
                    .is_some_and(|(_, _, lock)| lock == Some(LockView::Verifying))
            {
                HTCLIENT
            } else {
                let side =
                    resident_state(window, |resident| resident.dock.geometry().side()).flatten();
                dock::hit_test(window, side, lparam.0)
            };
            return LRESULT(hit as isize);
        }
        WM_ENTERSIZEMOVE if is_docked(window) => {
            if let Some(start) = window_bounds(window) {
                let _ = update_resident(window, |resident| {
                    resident.drag = Some(Drag {
                        start,
                        moving: false,
                    });
                });
            }
            return LRESULT(0);
        }
        WM_SIZING if is_docked(window) => {
            // SAFETY: WM_SIZING supplies an editable candidate RECT for the current resize.
            let proposed = unsafe { &mut *(lparam.0 as *mut RECT) };
            if let Some((work, side)) = resident_state(window, |resident| {
                (
                    resident.displays.active.work,
                    resident.dock.geometry().side(),
                )
            }) {
                dock::limit_resize(window, work, side, wparam.0 as u32, proposed);
            }
            return LRESULT(1);
        }
        WM_EXITSIZEMOVE if is_docked(window) => {
            // Let Windows commit the live frame or drag outline before reading its position.
            unsafe {
                let _ = PostMessageW(Some(window), FINISH_DRAG, WPARAM(0), LPARAM(0));
            }
            return LRESULT(0);
        }
        FINISH_DRAG => {
            finish_drag(window);
            return LRESULT(0);
        }
        WM_MOVING if is_docked(window) => {
            let _ = update_resident(window, |resident| {
                if let Some(drag) = &mut resident.drag {
                    drag.moving = true;
                }
            });
            return LRESULT(1);
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE | WM_DEVICECHANGE
            if is_docked(window)
                && (message == WM_DISPLAYCHANGE
                    || (message == WM_SETTINGCHANGE
                        && (wparam.0 == 0 || wparam.0 as u32 == SPI_SETWORKAREA.0))
                    || (message == WM_DEVICECHANGE && wparam.0 as u32 == DBT_DEVNODES_CHANGED)) =>
        {
            queue_display_refresh(window, false);
        }
        REFRESH_DISPLAYS => {
            update_display(
                window,
                if wparam.0 == 0 {
                    DisplayUpdate::Topology
                } else {
                    DisplayUpdate::Dpi
                },
            );
            return LRESULT(0);
        }
        WM_CLOSE if close_or_hide(window) => return LRESULT(0),
        WM_HOTKEY => {
            match resident_state(window, |resident| resident.hotkeys.action(wparam.0)).flatten() {
                Some(hotkeys::TOGGLE) => present(window, !presentation_requested(window)),
                Some(hotkeys::PIN) => toggle_sidebar_option(window, tray::PIN),
                _ => (),
            }
            return LRESULT(0);
        }
        edge::REVEAL => {
            let trigger = resident_state(window, |resident| {
                resident
                    .edge
                    .as_ref()
                    .filter(|_| {
                        resident.dock.geometry().side().is_some()
                            && !resident.sidebar.target_visible()
                    })
                    .map(Edge::window)
            })
            .flatten();
            if trigger.is_some_and(|edge| wparam.0 == edge::CLICK || Edge::hovered(edge)) {
                request_presentation(window, true, Request::Hover);
            }
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == SLIDE_TIMER => {
            if resident_state(window, |resident| resident.slide_timer) == Some(true) {
                update_pointer(window);
                apply_presentation(window, false);
            }
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == POINTER_TIMER => {
            update_pointer(window);
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == DISPLAY_TIMER => {
            update_display(window, DisplayUpdate::Poll);
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == CURSOR_MONITOR_TIMER => {
            update_display(window, DisplayUpdate::Pointer);
            return LRESULT(0);
        }
        instance::ACTIVATE_WINDOW => {
            present(window, true);
            return LRESULT(0);
        }
        tray::CALLBACK => {
            tray_notification(window, wparam.0, lparam.0);
            return LRESULT(0);
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as u32;
            if matches!(id, LANGUAGE_BUTTON | PASSWORD_BUTTON) {
                show_popup(window, id);
                return LRESULT(0);
            }
            if dispatch_command(window, id) {
                return LRESULT(0);
            }
        }
        WM_WTSSESSION_CHANGE
            if matches!(
                wparam.0 as u32,
                WTS_SESSION_LOCK
                    | WTS_SESSION_UNLOCK
                    | WTS_CONSOLE_DISCONNECT
                    | WTS_CONSOLE_CONNECT
                    | WTS_REMOTE_DISCONNECT
                    | WTS_REMOTE_CONNECT
                    | WTS_SESSION_LOGOFF
            ) =>
        {
            session_interrupted(window);
            return LRESULT(0);
        }
        WM_POWERBROADCAST if wparam.0 as u32 == PBT_APMSUSPEND => {
            session_interrupted(window);
            return LRESULT(1);
        }
        WM_QUERYENDSESSION => {
            session_interrupted(window);
            return LRESULT(1);
        }
        WM_POWERBROADCAST
            if is_docked(window)
                && matches!(
                    wparam.0 as u32,
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND
                ) =>
        {
            session_interrupted(window);
            queue_display_refresh(window, false);
            return LRESULT(1);
        }
        WM_PAINT => {
            if let Some((_, language, lock)) = chrome_snapshot(window) {
                native_ui::paint(window, language, lock, design_size(window));
                return LRESULT(0);
            }
        }
        WM_DRAWITEM
            if matches!(
                wparam.0 as u32,
                LANGUAGE_BUTTON | PASSWORD_BUTTON | UNLOCK_BUTTON | HIDE_BUTTON
            ) =>
        {
            if let Some((_, language, lock)) = chrome_snapshot(window) {
                // SAFETY: Windows supplies DRAWITEMSTRUCT for this owner-drawn native button.
                let item = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                return LRESULT(native_ui::draw_button(item, language, lock) as isize);
            }
        }
        CHROME_TAB => {
            if let Some((controls, _, lock)) = chrome_snapshot(window) {
                let backwards = lparam.0 != 0;
                if !controls.tab(wparam.0 as u32, backwards, lock)
                    && let Some(controller) = window_controller(window)
                {
                    let reason = if backwards {
                        COREWEBVIEW2_MOVE_FOCUS_REASON_PREVIOUS
                    } else {
                        COREWEBVIEW2_MOVE_FOCUS_REASON_NEXT
                    };
                    // SAFETY: The WebView2 controller belongs to the same STA as this window.
                    let _ = unsafe { controller.MoveFocus(reason) };
                }
            }
            return LRESULT(0);
        }
        STARTUP_FAILED => {
            let app = HOST.with_borrow(|host| host.as_ref().map(|host| host.app.clone()));
            if let Some(app) = app {
                // SAFETY: Called from the window message loop after the COM callback has returned.
                unsafe {
                    let message = HSTRING::from(format!(
                        "Couldn't start Microsoft Edge WebView2 (0x{:08X}).",
                        lparam.0 as u32
                    ));
                    let _ = MessageBoxW(Some(window), &message, TITLE, MB_OK | MB_ICONERROR);
                }
                app.exit(1);
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            if let Some(host) = disconnected_host() {
                host.app.exit(0);
            }
            return LRESULT(0);
        }
        WM_SIZE if design_size(window).is_some() => {
            // The WebView and native controls keep their full dimensions during the slide.
            return LRESULT(0);
        }
        WM_SIZE | WM_MOVE | WM_SETFOCUS => {
            if message == WM_SIZE {
                layout_chrome(window);
            }
            if let Some(controller) = window_controller(window) {
                // SAFETY: The cloned controller still belongs to this HWND and UI thread.
                let _ = unsafe {
                    match message {
                        WM_SIZE => set_bounds(window, &controller),
                        WM_MOVE => controller.NotifyParentWindowPositionChanged(),
                        _ => controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC),
                    }
                };
            } else if message == WM_SETFOCUS
                && let Some((controls, _, lock)) = chrome_snapshot(window)
            {
                controls.focus_first(lock);
            }
        }
        WM_DPICHANGED => {
            let dragging = resident_state(window, |resident| resident.drag.is_some()) == Some(true);
            if is_docked(window) && !dragging {
                queue_display_refresh(window, true);
                return LRESULT(0);
            }
            // SAFETY: Windows supplies a valid suggested RECT for WM_DPICHANGED.
            unsafe {
                let rect = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    window,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if dragging {
                layout_chrome(window);
                if let Some(controller) = window_controller(window) {
                    let _ = set_bounds(window, &controller);
                }
            }
            return LRESULT(0);
        }
        WM_GETMINMAXINFO if chrome_snapshot(window).is_some() => {
            // SAFETY: Windows supplies writable tracking limits for this message.
            unsafe {
                let limits = &mut *(lparam.0 as *mut MINMAXINFO);
                let (mut min_width, mut min_height) = dock::min_pixels(window);
                if let Some(work) = resident_state(window, |resident| resident.displays.active.work)
                {
                    min_width = min_width.min(work.right - work.left);
                    min_height = min_height.min(work.bottom - work.top);
                }
                limits.ptMinTrackSize.x = min_width;
                limits.ptMinTrackSize.y = min_height;
            }
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: Forward the original Windows message and its arguments unchanged.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn recreate_tray(window: HWND, message: u32) -> bool {
    let explorer_restarted = HOST.with_borrow(|host| {
        host.as_ref()
            .filter(|host| host.window == window)
            .and_then(|host| host.resident.as_ref())
            .is_some_and(|resident| resident.tray.taskbar_created == message)
    });
    if !explorer_restarted {
        return false;
    }
    // Explorer owns the notification area. Do not hold a window-state borrow while calling it.
    let replacement = Tray::new(window);
    HOST.with_borrow_mut(|host| {
        if let Some(resident) = host
            .as_mut()
            .filter(|host| host.window == window)
            .and_then(|host| host.resident.as_mut())
        {
            resident.tray.active = false;
            resident.tray = replacement;
        }
    });
    queue_display_refresh(window, false);
    true
}

fn show_popup(window: HWND, id: u32) {
    let pair = HOST.with_borrow(|host| {
        let chrome = host
            .as_ref()
            .filter(|host| host.window == window)?
            .chrome
            .as_ref()?;
        Some((chrome.controls, chrome.menu))
    });
    if let Some((controls, root)) = pair {
        // SAFETY: The menu belongs to the current host; the submenu index matches the toolbar button.
        let popup = unsafe { GetSubMenu(root, i32::from(id == PASSWORD_BUTTON)) };
        let _ = update_resident(window, |resident| resident.in_menu = true);
        let command = controls.popup(window, popup, id);
        let _ = update_resident(window, |resident| resident.in_menu = false);
        dispatch_command(window, command);
    }
}

fn dispatch_command(window: HWND, id: u32) -> bool {
    match id {
        MENU_ENGLISH => select_language(window, Language::English),
        MENU_CHINESE => select_language(window, Language::SimplifiedChinese),
        MENU_REMEMBER => toggle_remember_password(window),
        MENU_UNLOCK | UNLOCK_BUTTON => request_unlock(window),
        MENU_LOCK => lock_site(window),
        HIDE_BUTTON => return close_or_hide(window),
        _ => return false,
    }
    true
}

fn window_controller(window: HWND) -> Option<ICoreWebView2Controller> {
    HOST.with_borrow(|host| {
        host.as_ref()
            .filter(|host| host.window == window)
            .and_then(|host| host.controller.clone())
    })
}
