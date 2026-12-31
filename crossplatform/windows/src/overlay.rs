//! overlay.rs
//! The choice list for a Japanese word (window thread): a small popup at the text
//! cursor. The text itself is always in the app. The popup never takes focus and
//! lets clicks through. The hook thread hands it a `List` with `publish`. It
//! exists only while a pair that composes is active, and also takes the hook's
//! questions about password fields, which are too slow for the hook to ask.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, PoisonError};

use jpk_compose::List;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen, CreateSolidBrush, DeleteDC,
    DeleteObject, EndPaint, FillRect, GetDC, GetMonitorInfoW, GetTextExtentPoint32W, InvalidateRect,
    MonitorFromPoint, ReleaseDC, RoundRect, SelectObject, SetBkMode, SetTextColor, TextOutW,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, FW_NORMAL, HDC, HFONT, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, KillTimer, PostMessageW, RegisterClassW, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow,
    HTTRANSPARENT, HWND_TOPMOST, LWA_ALPHA, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_MOUSEACTIVATE,
    WM_NCHITTEST, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::pairs::PairId;
use crate::{caret, focus};

/// A new list is waiting.
const WM_APP_LIST: u32 = 0x8000 + 10; // WM_APP + 10
/// Is the focused field a password box? wParam: the composition that asks,
/// lParam: how many milliseconds to wait first.
const WM_APP_CHECK: u32 = 0x8000 + 11; // WM_APP + 11

const CHECK_TIMER: usize = 1;

static HWND_OVERLAY: AtomicIsize = AtomicIsize::new(0);
/// The newest list the window has not taken yet; inner `None` = close it. Held
/// only to move a value in or out, so the hook never waits for it.
static PENDING: Mutex<Option<Option<List>>> = Mutex::new(None);
/// A list was closed since the window last looked, so the next one needs the
/// text cursor found again even if the window never saw it closed.
static ENDED: AtomicBool = AtomicBool::new(false);

struct Ui {
    list: Option<List>,
    /// Where the text cursor is, found once each time a list opens.
    anchor: Option<RECT>,
    scale: f32,
    fonts: Option<(f32, HFONT, HFONT)>,
}

thread_local! {
    /// The composition a delayed check is for.
    static ASKING: Cell<u32> = const { Cell::new(0) };
    static UI: RefCell<Ui> = const { RefCell::new(Ui { list: None, anchor: None, scale: 1.0, fonts: None }) };
}

/// Called from the hook thread: hand over the new list (None = close).
pub fn publish(list: Option<List>) {
    let h = HWND_OVERLAY.load(Ordering::Relaxed);
    if h == 0 {
        return;
    }
    if list.is_none() {
        ENDED.store(true, Ordering::Relaxed);
    }
    let replaced = PENDING.lock().unwrap_or_else(PoisonError::into_inner).replace(list);
    // Otherwise a message for it is already on the way.
    if replaced.is_none() {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), WM_APP_LIST, WPARAM(0), LPARAM(0));
        }
    }
}

/// Called from the hook thread when a composition starts: `hook::no_password`
/// gets the answer. In a password field the composition is dropped instead.
/// `wait`: milliseconds to give the app for moving the focus first.
pub fn check_password(composition: u32, wait: u32) {
    let h = HWND_OVERLAY.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), WM_APP_CHECK, WPARAM(composition as usize), LPARAM(wait as isize));
        }
    }
}

/// Destroy the popup and everything it holds.
pub fn destroy() {
    let h = HWND_OVERLAY.swap(0, Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = DestroyWindow(HWND(h as *mut _));
        }
    }
    *PENDING.lock().unwrap_or_else(PoisonError::into_inner) = None;
    UI.with(|u| {
        let mut ui = u.borrow_mut();
        ui.list = None;
        ui.anchor = None;
        delete_fonts(&mut ui);
    });
}

/// Create the (hidden) popup, if it doesn't exist yet.
pub fn create() {
    if HWND_OVERLAY.load(Ordering::Relaxed) != 0 {
        return;
    }
    unsafe {
        let hinst = GetModuleHandleW(None).map(|m| HINSTANCE(m.0)).unwrap_or_default();
        let class = w!("NovaKeyOverlay");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
            class,
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            hinst,
            None,
        )
        .unwrap_or_default();
        // `publish` posts nothing while an old list is still waiting.
        *PENDING.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 250, LWA_ALPHA);
        HWND_OVERLAY.store(hwnd.0 as isize, Ordering::Relaxed);
    }
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

const BG: (u8, u8, u8) = (255, 255, 255);
const BORDER: (u8, u8, u8) = (190, 196, 206);
const TEXT: (u8, u8, u8) = (30, 30, 30);
const FOCUS_BG: (u8, u8, u8) = (220, 235, 255);
const GREY: (u8, u8, u8) = (130, 130, 130);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

unsafe fn text_size(hdc: HDC, s: &str) -> SIZE {
    let mut sz = SIZE::default();
    let w = wide(s);
    let _ = GetTextExtentPoint32W(hdc, &w, &mut sz);
    sz
}

unsafe fn make_font(px: f32) -> HFONT {
    CreateFontW(
        -(px.round() as i32),
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        0,
        w!("Yu Gothic UI"),
    )
}

fn delete_fonts(ui: &mut Ui) {
    if let Some((_, a, b)) = ui.fonts.take() {
        for font in [a, b] {
            unsafe {
                let _ = DeleteObject(font);
            }
        }
    }
}

/// (list, hint) fonts for the current scale, created once per scale.
fn fonts(ui: &mut Ui) -> (HFONT, HFONT) {
    if ui.fonts.map(|f| f.0) != Some(ui.scale) {
        delete_fonts(ui);
        unsafe {
            let s = ui.scale;
            ui.fonts = Some((s, make_font(17.0 * s), make_font(12.0 * s)));
        }
    }
    let f = ui.fonts.unwrap();
    (f.1, f.2)
}

/// Measure (and, if `paint`, draw) the list. Returns the popup's size.
unsafe fn render(hdc: HDC, list: &List, scale: f32, (font, small): (HFONT, HFONT), paint: bool) -> SIZE {
    const HINT: &str = "1–9 or Enter pick · ← → word · Esc close";
    let pad = (8.0 * scale) as i32;
    let gap = (3.0 * scale) as i32;
    SetBkMode(hdc, TRANSPARENT);

    SelectObject(hdc, small);
    let hint = text_size(hdc, HINT);
    SelectObject(hdc, font);
    let row_h = text_size(hdc, "あA").cy + gap * 2;
    let number_w = text_size(hdc, "9").cx + (8.0 * scale) as i32;
    let widest = list.items.iter().map(|item| number_w + text_size(hdc, item).cx).max().unwrap_or(0);
    let width = widest.max(hint.cx) + pad * 2;

    let mut y = pad / 2;
    for (i, item) in list.items.iter().enumerate() {
        if paint {
            if i == list.selected {
                let row = RECT { left: pad / 2, top: y, right: width - pad / 2, bottom: y + row_h };
                let brush = CreateSolidBrush(rgb(FOCUS_BG.0, FOCUS_BG.1, FOCUS_BG.2));
                FillRect(hdc, &row, brush);
                let _ = DeleteObject(brush);
            }
            SetTextColor(hdc, rgb(GREY.0, GREY.1, GREY.2));
            let _ = TextOutW(hdc, pad, y + gap, &wide(&(i + 1).to_string()));
            SetTextColor(hdc, rgb(TEXT.0, TEXT.1, TEXT.2));
            let _ = TextOutW(hdc, pad + number_w, y + gap, &wide(item));
        }
        y += row_h;
    }
    y += gap;
    if paint {
        SelectObject(hdc, small);
        SetTextColor(hdc, rgb(GREY.0, GREY.1, GREY.2));
        let _ = TextOutW(hdc, pad, y, &wide(HINT));
    }
    SIZE { cx: width, cy: y + hint.cy + pad / 2 }
}

/// Size and place the popup under (or above) the text cursor, inside the monitor.
unsafe fn place(hwnd: HWND, ui: &mut Ui) {
    let Some(list) = ui.list.clone() else { return };
    let Some(anchor) = ui.anchor else { return };
    let pt = POINT { x: anchor.left, y: anchor.bottom };
    let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
    let (mut dx, mut dy) = (96u32, 96u32);
    let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    ui.scale = dx as f32 / 96.0;
    let f = fonts(ui);
    let hdc = GetDC(hwnd);
    let size = render(hdc, &list, ui.scale, f, false);
    ReleaseDC(hwnd, hdc);

    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(mon, &mut mi);
    let work = mi.rcWork;
    let margin = (4.0 * ui.scale) as i32;
    let mut x = anchor.left;
    let mut y = anchor.bottom + margin;
    if y + size.cy > work.bottom {
        y = anchor.top - margin - size.cy;
    }
    x = x.min(work.right - size.cx).max(work.left);
    y = y.min(work.bottom - size.cy).max(work.top);
    let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, size.cx, size.cy, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    let _ = InvalidateRect(hwnd, None, false);
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    UI.with(|u| {
        let mut ui = u.borrow_mut();
        let Some(list) = ui.list.clone() else { return };
        let scale = ui.scale;
        let f = fonts(&mut ui);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        let mem = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem, bmp);
        // Background and border.
        let bg = CreateSolidBrush(rgb(BG.0, BG.1, BG.2));
        FillRect(mem, &rc, bg);
        let pen = CreatePen(PS_SOLID, 1, rgb(BORDER.0, BORDER.1, BORDER.2));
        let old_pen = SelectObject(mem, pen);
        let old_brush = SelectObject(mem, bg);
        let rad = (10.0 * scale) as i32;
        let _ = RoundRect(mem, 0, 0, w, h, rad, rad);
        SelectObject(mem, old_pen);
        SelectObject(mem, old_brush);
        let _ = DeleteObject(pen);
        let _ = DeleteObject(bg);
        render(mem, &list, scale, f, true);
        let _ = BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
    });
    let _ = EndPaint(hwnd, &ps);
}

/// Show the waiting list, or close the popup.
unsafe fn show_pending(hwnd: HWND) {
    if ENDED.swap(false, Ordering::Relaxed) {
        UI.with(|u| u.borrow_mut().anchor = None);
    }
    // Opening: find the text cursor once. Done before anything is borrowed or
    // taken: the lookup waits for another process, and this window can get
    // messages meanwhile.
    let opening = matches!(*PENDING.lock().unwrap_or_else(PoisonError::into_inner), Some(Some(_)));
    let found = (opening && UI.with(|u| u.borrow().anchor.is_none())).then(caret::locate);
    let pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner).take();
    let Some(list) = pending else { return };
    UI.with(|u| {
        let mut ui = u.borrow_mut();
        ui.list = list;
        if ui.list.is_some() {
            ui.anchor = ui.anchor.or(found);
            place(hwnd, &mut ui);
        } else {
            ui.anchor = None;
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    });
}

fn check(composition: u32) {
    if focus::check_now() {
        crate::hook::reset_engine();
    } else if crate::active_pair() == PairId::EnKo && focus::korean_ime_composes() {
        // Windows' own Korean keyboard makes the Hangul. No answer: the letters go
        // to it as typed.
    } else {
        crate::hook::no_password(composition);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_LIST => {
            show_pending(hwnd);
            LRESULT(0)
        }
        WM_APP_CHECK => {
            let (composition, wait) = (wparam.0 as u32, lparam.0 as u32);
            ASKING.set(composition);
            // A newer check replaces the timer of an older one.
            if wait == 0 || SetTimer(hwnd, CHECK_TIMER, wait, None) == 0 {
                check(composition);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == CHECK_TIMER => {
            let _ = KillTimer(hwnd, CHECK_TIMER);
            check(ASKING.get());
            LRESULT(0)
        }
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
