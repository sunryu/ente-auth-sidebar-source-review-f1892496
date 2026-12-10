use std::cell::RefCell;

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Direct2D::{
                Common::{D2D_RECT_F, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
                D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
                D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT,
                D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
            },
            DirectWrite::{
                DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_TEXT_ALIGNMENT_CENTER, DWriteCreateFactory, IDWriteFactory,
                IDWriteFontCollection,
            },
            Dwm::{
                DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DwmSetWindowAttribute,
            },
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::{
                BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_WINDOW, COLOR_WINDOWTEXT,
                CreateFontW, DEFAULT_CHARSET, DT_CENTER, DT_NOPREFIX, DT_WORDBREAK, DeleteObject,
                DrawTextW, EndPaint, FillRect, GetSysColor, GetSysColorBrush, HDC, HGDIOBJ,
                InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SelectObject, SetTextColor,
            },
        },
        UI::{
            Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED},
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{
                EnableWindow, GetKeyState, SetFocus, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_TAB,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, Error, PCWSTR, Result, w},
};

use crate::language::Language;

pub const TOOLBAR_HEIGHT: i32 = 54;
pub const LANGUAGE_BUTTON: u32 = 201;
pub const PASSWORD_BUTTON: u32 = 202;
pub const UNLOCK_BUTTON: u32 = 203;
pub const HIDE_BUTTON: u32 = 204;
pub const CHROME_TAB: u32 = WM_APP + 12;

const BAR: u32 = 0x171827;
const BACKGROUND: u32 = 0x10111D;
const CARD: u32 = 0x1B1D30;
const BORDER: u32 = 0x353852;
const TEXT: u32 = 0xF3F1FF;
const MUTED: u32 = 0xB5B8D0;
const ACCENT: u32 = 0xC5B3FF;
const WARNING: u32 = 0xFFD1B5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockView {
    Ready,
    Verifying,
    Opening,
    Restart,
    Unavailable,
    Failed,
}

impl LockView {
    pub fn accepts_unlock(self) -> bool {
        matches!(self, Self::Ready | Self::Unavailable | Self::Failed)
    }

    fn copy(self, language: Language) -> (&'static str, &'static str) {
        let chinese = language == Language::SimplifiedChinese;
        match (self, chinese) {
            (Self::Ready, true) => ("解锁 Ente Auth", "验证后即可使用已保存的密码。"),
            (Self::Verifying, true) => ("验证身份", "请在 Windows 安全窗口中完成验证。"),
            (Self::Opening, true) => ("正在打开 Ente Auth", "正在载入网页。"),
            (Self::Restart, true) => ("已关闭记住密码", "请重启应用以使用普通浏览器配置。"),
            (Self::Unavailable, true) => (
                "Windows Hello 不可用",
                "此 Windows 会话无法使用 Hello。你可以重试，或在“密码”中关闭记住密码后重启。",
            ),
            (Self::Failed, true) => ("验证未通过", "请再次使用 Windows Hello 解锁。"),
            (Self::Ready, false) => ("Unlock Ente Auth", "Verify to use your saved passwords."),
            (Self::Verifying, false) => (
                "Verify your identity",
                "Complete verification in the Windows Security dialog.",
            ),
            (Self::Opening, false) => ("Opening Ente Auth", "Loading the webpage."),
            (Self::Restart, false) => (
                "Password saving is off",
                "Restart to open the regular browser profile.",
            ),
            (Self::Unavailable, false) => (
                "Windows Hello unavailable",
                "Try again, or turn off Remember and autofill in Password and restart.",
            ),
            (Self::Failed, false) => (
                "Verification failed",
                "Try unlocking with Windows Hello again.",
            ),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Controls {
    language: HWND,
    password: HWND,
    unlock: HWND,
    hide: Option<HWND>,
}

impl Controls {
    pub fn new(window: HWND, language: Language, docked: bool) -> Result<Self> {
        let chinese = language == Language::SimplifiedChinese;
        let controls = Self {
            language: button(
                window,
                LANGUAGE_BUTTON,
                if chinese {
                    w!("网页语言")
                } else {
                    w!("Language")
                },
            )?,
            password: button(
                window,
                PASSWORD_BUTTON,
                if chinese {
                    w!("密码")
                } else {
                    w!("Password")
                },
            )?,
            unlock: button(
                window,
                UNLOCK_BUTTON,
                if chinese {
                    w!("使用 Windows Hello 解锁")
                } else {
                    w!("Unlock with Windows Hello")
                },
            )?,
            hide: if docked {
                Some(button(
                    window,
                    HIDE_BUTTON,
                    if chinese {
                        w!("隐藏窗口")
                    } else {
                        w!("Hide window")
                    },
                )?)
            } else {
                None
            },
        };
        // SAFETY: These attributes affect the visible frame of this live top-level window only.
        unsafe {
            let dark = BOOL::from(true);
            let caption = color_ref(BAR);
            let text = color_ref(TEXT);
            let _ = DwmSetWindowAttribute(
                window,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark).cast(),
                size_of::<BOOL>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                window,
                DWMWA_CAPTION_COLOR,
                (&raw const caption).cast(),
                size_of::<u32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                window,
                DWMWA_TEXT_COLOR,
                (&raw const text).cast(),
                size_of::<u32>() as u32,
            );
        }
        Ok(controls)
    }

    pub fn layout(self, window: HWND, lock: Option<LockView>, design_size: Option<(i32, i32)>) {
        let mut bounds = RECT::default();
        // SAFETY: These are child controls of the live window, on the same UI thread.
        unsafe {
            if GetClientRect(window, &mut bounds).is_err() {
                return;
            }
            let dpi = dpi_factor(window);
            let (width, height) = design_size.unwrap_or((bounds.right, bounds.bottom));
            let width = width as f32 / dpi;
            let height = height as f32 / dpi;
            let hide_space = if self.hide.is_some() { 42.0 } else { 0.0 };
            let item_width = ((width - 52.0 - hide_space) / 2.0).clamp(1.0, 104.0);
            let password_left = width - 16.0 - hide_space - item_width;
            position(
                self.language,
                rect(password_left - 8.0 - item_width, 10.0, item_width, 34.0),
                dpi,
            );
            position(
                self.password,
                rect(password_left, 10.0, item_width, 34.0),
                dpi,
            );
            if let Some(hide) = self.hide {
                position(hide, rect(width - 50.0, 10.0, 34.0, 34.0), dpi);
            }
            if let Some(lock) = lock {
                let layout = LockLayout::new(width, height);
                position(self.unlock, layout.button, dpi);
                let _ = EnableWindow(self.unlock, lock.accepts_unlock());
                let _ = ShowWindow(self.unlock, SW_SHOWNA);
                let _ = InvalidateRect(Some(self.unlock), None, false);
            } else {
                let _ = ShowWindow(self.unlock, SW_HIDE);
            }
        }
    }

    pub fn focus_first(self, lock: Option<LockView>) {
        let target = if lock.is_some_and(LockView::accepts_unlock) {
            self.unlock
        } else {
            self.language
        };
        // SAFETY: The target is a child control on the same UI thread.
        let _ = unsafe { SetFocus(Some(target)) };
    }

    pub fn focus_from_page(self, backwards: bool) {
        let target = if backwards {
            self.hide.unwrap_or(self.password)
        } else {
            self.language
        };
        // SAFETY: The target is a child control on the same UI thread.
        let _ = unsafe { SetFocus(Some(target)) };
    }

    pub fn tab(self, id: u32, backwards: bool, lock: Option<LockView>) -> bool {
        let order = [
            Some((LANGUAGE_BUTTON, self.language)),
            Some((PASSWORD_BUTTON, self.password)),
            self.hide.map(|hide| (HIDE_BUTTON, hide)),
            lock.is_some_and(LockView::accepts_unlock)
                .then_some((UNLOCK_BUTTON, self.unlock)),
        ];
        let Some(index) = order
            .iter()
            .position(|item| item.is_some_and(|(id_at_index, _)| id_at_index == id))
        else {
            return false;
        };
        let next = if backwards {
            order[..index].iter().rev().flatten().next()
        } else {
            order[index + 1..].iter().flatten().next()
        };
        let Some((_, target)) = next.copied().or_else(|| {
            lock.map(|_| {
                if backwards {
                    order
                        .iter()
                        .rev()
                        .flatten()
                        .next()
                        .copied()
                        .unwrap_or((LANGUAGE_BUTTON, self.language))
                } else {
                    (LANGUAGE_BUTTON, self.language)
                }
            })
        }) else {
            return false;
        };
        // SAFETY: The target is a child control on the same UI thread.
        let _ = unsafe { SetFocus(Some(target)) };
        true
    }

    pub fn popup(self, window: HWND, menu: HMENU, id: u32) -> u32 {
        let button = if id == LANGUAGE_BUTTON {
            self.language
        } else {
            self.password
        };
        let mut bounds = RECT::default();
        // SAFETY: The popup and its owner are live on this UI thread. The returned command comes from our menu.
        unsafe {
            if GetWindowRect(button, &mut bounds).is_err() {
                return 0;
            }
            TrackPopupMenu(
                menu,
                TPM_RIGHTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
                bounds.right,
                bounds.bottom + 4,
                None,
                window,
                None,
            )
            .0 as u32
        }
    }
}

fn button(window: HWND, id: u32, label: PCWSTR) -> Result<HWND> {
    let visible = if id == UNLOCK_BUTTON {
        WINDOW_STYLE::default()
    } else {
        WS_VISIBLE
    };
    // SAFETY: BUTTON is a Windows system class; its child ID and label are valid for this window.
    unsafe {
        let child = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            label,
            WS_CHILD | WS_TABSTOP | visible | WINDOW_STYLE(BS_OWNERDRAW as u32),
            0,
            0,
            0,
            0,
            Some(window),
            Some(HMENU(id as usize as *mut _)),
            None,
            None,
        )?;
        if !SetWindowSubclass(child, Some(button_proc), 1, id as usize).as_bool() {
            return Err(Error::from_thread());
        }
        Ok(child)
    }
}

unsafe extern "system" fn button_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass: usize,
    id: usize,
) -> LRESULT {
    // SAFETY: These messages and arguments originate from the system BUTTON window.
    unsafe {
        if message == WM_KEYDOWN && wparam.0 == VK_TAB.0 as usize {
            if let Ok(parent) = GetParent(window) {
                let backwards = GetKeyState(VK_SHIFT.0 as i32) < 0;
                let _ = PostMessageW(
                    Some(parent),
                    CHROME_TAB,
                    WPARAM(id),
                    LPARAM(backwards as isize),
                );
            }
            return LRESULT(0);
        }
        if message == WM_KEYDOWN && wparam.0 == VK_RETURN.0 as usize {
            let _ = PostMessageW(Some(window), BM_CLICK, WPARAM(0), LPARAM(0));
            return LRESULT(0);
        }
        if message == WM_KEYDOWN
            && wparam.0 == VK_ESCAPE.0 as usize
            && let Ok(parent) = GetParent(window)
        {
            let _ = PostMessageW(Some(parent), WM_CLOSE, WPARAM(0), LPARAM(0));
            return LRESULT(0);
        }
        if message == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(window, Some(button_proc), subclass);
        }
        DefSubclassProc(window, message, wparam, lparam)
    }
}

fn position(window: HWND, bounds: D2D_RECT_F, dpi: f32) {
    // SAFETY: The HWND is a child of the calling layout's window.
    unsafe {
        let _ = SetWindowPos(
            window,
            None,
            (bounds.left * dpi).round() as i32,
            (bounds.top * dpi).round() as i32,
            ((bounds.right - bounds.left) * dpi).round() as i32,
            ((bounds.bottom - bounds.top) * dpi).round() as i32,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

pub fn toolbar_pixels(window: HWND) -> i32 {
    (TOOLBAR_HEIGHT as f32 * dpi_factor(window)).round() as i32
}

fn dpi_factor(window: HWND) -> f32 {
    // SAFETY: Reads the effective DPI of a live window on this thread.
    unsafe { GetDpiForWindow(window).max(96) as f32 / 96.0 }
}

struct LockLayout {
    card: D2D_RECT_F,
    button: D2D_RECT_F,
    scale: f32,
}

impl LockLayout {
    fn new(width: f32, height: f32) -> Self {
        let toolbar = TOOLBAR_HEIGHT as f32;
        let scale = ((height - toolbar - 24.0) / 264.0)
            .min((width - 16.0) / 256.0)
            .clamp(0.15, 1.0);
        let card_width = (width - 48.0 * scale).clamp(1.0, 360.0);
        let card_height = 264.0 * scale;
        let left = (width - card_width) / 2.0;
        let top = toolbar + ((height - toolbar - card_height) / 2.0).max(2.0);
        let card = rect(left, top, card_width, card_height);
        let button = rect(
            left + 24.0 * scale,
            top + 194.0 * scale,
            (card_width - 48.0 * scale).max(1.0),
            46.0 * scale,
        );
        Self {
            card,
            button,
            scale,
        }
    }
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    }
}

fn inset_rect(bounds: D2D_RECT_F, inset: f32) -> D2D_RECT_F {
    rect(
        bounds.left + inset,
        bounds.top + inset,
        (bounds.right - bounds.left - 2.0 * inset).max(0.0),
        (bounds.bottom - bounds.top - 2.0 * inset).max(0.0),
    )
}

pub fn paint(
    window: HWND,
    language: Language,
    lock: Option<LockView>,
    design_size: Option<(i32, i32)>,
) {
    let mut state = PAINTSTRUCT::default();
    let mut bounds = RECT::default();
    // SAFETY: The native window is handling WM_PAINT and owns the associated DC.
    unsafe {
        let dc = BeginPaint(window, &mut state);
        if GetClientRect(window, &mut bounds).is_ok() {
            let dpi = dpi_factor(window);
            let (width, height) = design_size.unwrap_or((bounds.right, bounds.bottom));
            let width = width as f32 / dpi;
            let height = height as f32 / dpi;
            let drawn = with_canvas(dc, bounds, dpi, |canvas| {
                canvas.clear(BACKGROUND);
                canvas.fill(rect(0.0, 0.0, width, TOOLBAR_HEIGHT as f32), 0.0, BAR);
                canvas.fill(
                    rect(0.0, TOOLBAR_HEIGHT as f32 - 1.0, width, 1.0),
                    0.0,
                    BORDER,
                );
                canvas.lock_icon(rect(16.0, 12.0, 30.0, 30.0), 0.65);
                if let Some(view) = lock {
                    let layout = LockLayout::new(width, height);
                    let center = width / 2.0;
                    let card = layout.card;
                    let scale = layout.scale;
                    let card_width = card.right - card.left;
                    let (title, description) = view.copy(language);
                    canvas.fill(
                        rect(
                            card.left,
                            card.top + 5.0 * scale,
                            card_width,
                            card.bottom - card.top,
                        ),
                        20.0 * scale,
                        0x0B0C16,
                    );
                    canvas.fill(card, 20.0 * scale, CARD);
                    canvas.stroke(inset_rect(card, 0.5), 20.0 * scale, BORDER);
                    canvas.lock_icon(
                        rect(
                            center - 25.0 * scale,
                            card.top + 25.0 * scale,
                            50.0 * scale,
                            50.0 * scale,
                        ),
                        1.0,
                    );
                    let heading_color = if matches!(view, LockView::Failed | LockView::Unavailable)
                    {
                        WARNING
                    } else {
                        TEXT
                    };
                    let title_size = if view == LockView::Unavailable && card_width < 292.0 {
                        20.0
                    } else {
                        24.0
                    };
                    canvas.text(
                        title,
                        rect(
                            card.left + 14.0 * scale,
                            card.top + 90.0 * scale,
                            (card_width - 28.0 * scale).max(1.0),
                            41.0 * scale,
                        ),
                        language,
                        title_size * scale,
                        DWRITE_FONT_WEIGHT_SEMI_BOLD,
                        heading_color,
                    )?;
                    canvas.text(
                        description,
                        rect(
                            card.left + 23.0 * scale,
                            card.top + 132.0 * scale,
                            (card_width - 46.0 * scale).max(1.0),
                            54.0 * scale,
                        ),
                        language,
                        14.0 * scale,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        MUTED,
                    )?;
                }
                Ok(())
            });
            if drawn.is_err() {
                let message = lock.map(|view| view.copy(language).0).unwrap_or_default();
                bounds.top = toolbar_pixels(window) + 24;
                fallback_text(dc, bounds, message, language);
            }
        }
        let _ = EndPaint(window, &state);
    }
}

pub fn draw_button(item: &DRAWITEMSTRUCT, language: Language, lock: Option<LockView>) -> bool {
    let chinese = language == Language::SimplifiedChinese;
    let primary = item.CtlID == UNLOCK_BUTTON;
    let caption = match (item.CtlID, chinese, lock) {
        (LANGUAGE_BUTTON, true, _) => "网页语言  ▾",
        (LANGUAGE_BUTTON, false, _) => "Language  ▾",
        (PASSWORD_BUTTON, true, _) => "密码  ▾",
        (PASSWORD_BUTTON, false, _) => "Password  ▾",
        (HIDE_BUTTON, _, _) => "×",
        (UNLOCK_BUTTON, true, Some(LockView::Verifying)) => "正在验证…",
        (UNLOCK_BUTTON, false, Some(LockView::Verifying)) => "Verifying…",
        (UNLOCK_BUTTON, true, Some(LockView::Opening)) => "正在打开…",
        (UNLOCK_BUTTON, false, Some(LockView::Opening)) => "Opening…",
        (UNLOCK_BUTTON, true, Some(LockView::Restart)) => "请重启应用",
        (UNLOCK_BUTTON, false, Some(LockView::Restart)) => "Restart the app",
        (UNLOCK_BUTTON, true, _) => "使用 Windows Hello 解锁",
        (UNLOCK_BUTTON, false, _) => "Unlock with Windows Hello",
        _ => return false,
    };
    let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
    let dpi = dpi_factor(item.hwndItem);
    let bounds = item.rcItem;
    let draw = with_canvas(item.hDC, bounds, dpi, |canvas| {
        let bounds = rect(
            0.0,
            0.0,
            (bounds.right - bounds.left) as f32 / dpi,
            (bounds.bottom - bounds.top) as f32 / dpi,
        );
        canvas.clear(if primary { CARD } else { BAR });
        let (background, foreground) = match (primary, disabled, selected) {
            (true, true, _) => (0x32334B, MUTED),
            (true, false, true) => (0xB5A0FA, 0x1C1538),
            (true, false, false) => (ACCENT, 0x1C1538),
            (false, _, true) => (0x363951, TEXT),
            (false, _, false) => (0x25283B, TEXT),
        };
        let rounded = if primary { 10.0 } else { 8.0 };
        canvas.fill(inset_rect(bounds, 1.0), rounded, background);
        if focused {
            canvas.stroke(
                inset_rect(bounds, 1.0),
                rounded,
                if primary { TEXT } else { ACCENT },
            );
        }
        canvas.text(
            caption,
            bounds,
            language,
            if primary {
                14.0 * ((bounds.bottom - bounds.top) / 46.0).clamp(0.15, 1.0)
            } else if item.CtlID == HIDE_BUTTON {
                19.0
            } else {
                12.0
            },
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            foreground,
        )
    });
    if draw.is_err() {
        fallback_text(item.hDC, bounds, caption, language);
    }
    true
}

fn fallback_text(dc: HDC, mut bounds: RECT, caption: &str, language: Language) {
    let mut text: Vec<u16> = caption.encode_utf16().collect();
    // SAFETY: The caller owns the paint DC. Uses the system colors if Direct2D cannot render.
    unsafe {
        let _ = FillRect(dc, &bounds, GetSysColorBrush(COLOR_WINDOW));
        let _ = SetTextColor(dc, COLORREF(GetSysColor(COLOR_WINDOWTEXT)));
        let font = CreateFontW(
            -16,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            font_and_locale(language).0,
        );
        let previous = (!font.is_invalid()).then(|| SelectObject(dc, HGDIOBJ(font.0)));
        let _ = DrawTextW(
            dc,
            &mut text,
            &mut bounds,
            DT_CENTER | DT_WORDBREAK | DT_NOPREFIX,
        );
        if let Some(previous) = previous {
            if !previous.is_invalid() {
                let _ = SelectObject(dc, previous);
            }
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
    }
}

struct Canvas {
    target: ID2D1DCRenderTarget,
    write: IDWriteFactory,
    brush: ID2D1SolidColorBrush,
}

thread_local! {
    static CANVAS: RefCell<Option<Canvas>> = const { RefCell::new(None) };
}

fn with_canvas(
    dc: HDC,
    bounds: RECT,
    dpi: f32,
    paint: impl FnOnce(&Canvas) -> Result<()>,
) -> Result<()> {
    CANVAS.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = Some(Canvas::new()?);
        }
        let canvas = slot.as_ref().expect("initialized Direct2D canvas");
        // SAFETY: The software target is reused only on the painting thread; the DC is live for this frame.
        let result = unsafe {
            canvas.target.BindDC(dc, &bounds)?;
            canvas.target.SetDpi(dpi * 96.0, dpi * 96.0);
            canvas.target.BeginDraw();
            let drawn = paint(canvas);
            drawn.and(canvas.target.EndDraw(None, None))
        };
        if result.is_err() {
            *slot = None;
        }
        result
    })
}

pub fn release_canvas() {
    CANVAS.take();
}

impl Canvas {
    fn new() -> Result<Self> {
        // SAFETY: The single-threaded Direct2D factory and its target are owned by the UI thread.
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let target = factory.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                ..Default::default()
            })?;
            let write = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let brush = target.CreateSolidColorBrush(&color(TEXT), None)?;
            Ok(Self {
                target,
                write,
                brush,
            })
        }
    }

    fn clear(&self, tint: u32) {
        // SAFETY: Called during an active draw on this canvas's thread.
        unsafe { self.target.Clear(Some(&color(tint))) };
    }

    fn fill(&self, bounds: D2D_RECT_F, corner: f32, tint: u32) {
        // SAFETY: The brush and rectangle are used by this canvas during a draw.
        unsafe {
            self.brush.SetColor(&color(tint));
            self.target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: bounds,
                    radiusX: corner,
                    radiusY: corner,
                },
                &self.brush,
            );
        }
    }

    fn stroke(&self, bounds: D2D_RECT_F, corner: f32, tint: u32) {
        // SAFETY: The target and brush belong to the current draw.
        unsafe {
            self.brush.SetColor(&color(tint));
            self.target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: bounds,
                    radiusX: corner,
                    radiusY: corner,
                },
                &self.brush,
                1.0,
                None,
            );
        }
    }

    fn text(
        &self,
        text: &str,
        bounds: D2D_RECT_F,
        language: Language,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        tint: u32,
    ) -> Result<()> {
        let (font, locale) = font_and_locale(language);
        let text: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: DirectWrite receives the exact UTF-16 code units and uses the system font collection.
        unsafe {
            let format = self.write.CreateTextFormat(
                font,
                None::<&IDWriteFontCollection>,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                locale,
            )?;
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            self.brush.SetColor(&color(tint));
            self.target.DrawText(
                &text,
                &format,
                &bounds,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        Ok(())
    }

    fn lock_icon(&self, bounds: D2D_RECT_F, scale: f32) {
        self.fill(bounds, 12.0 * scale, 0x30254F);
        let cx = (bounds.left + bounds.right) / 2.0;
        let cy = (bounds.top + bounds.bottom) / 2.0;
        self.stroke(
            rect(
                cx - 6.0 * scale,
                cy - 11.0 * scale,
                12.0 * scale,
                15.0 * scale,
            ),
            6.0 * scale,
            ACCENT,
        );
        self.fill(
            rect(
                cx - 10.0 * scale,
                cy - 3.0 * scale,
                20.0 * scale,
                13.0 * scale,
            ),
            3.0 * scale,
            ACCENT,
        );
        self.fill(
            rect(cx - 1.7 * scale, cy + 1.3 * scale, 3.4 * scale, 3.4 * scale),
            1.7 * scale,
            0x30254F,
        );
    }
}

fn font_and_locale(language: Language) -> (PCWSTR, PCWSTR) {
    match language {
        Language::English => (w!("Segoe UI"), w!("en-US")),
        Language::SimplifiedChinese => (w!("Microsoft YaHei UI"), w!("zh-CN")),
    }
}

const fn color(tint: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((tint >> 16) & 255) as f32 / 255.0,
        g: ((tint >> 8) & 255) as f32 / 255.0,
        b: (tint & 255) as f32 / 255.0,
        a: 1.0,
    }
}

const fn color_ref(tint: u32) -> u32 {
    ((tint & 255) << 16) | (tint & 0x00FF00) | ((tint >> 16) & 255)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlock_button_stays_inside_the_card_at_sidebar_widths() {
        for (width, height) in [
            (192.0, 230.0),
            (320.0, 360.0),
            (400.0, 704.0),
            (600.0, 760.0),
        ] {
            let layout = LockLayout::new(width, height);
            assert!(layout.card.left >= 0.0 && layout.card.right <= width);
            assert!(layout.card.top >= TOOLBAR_HEIGHT as f32 && layout.card.bottom <= height);
            assert!(
                layout.button.left > layout.card.left && layout.button.right < layout.card.right
            );
            assert!(
                layout.button.top > layout.card.top && layout.button.bottom < layout.card.bottom
            );
        }
    }
}
