//! overlay.rs
//! The floating composition box (window thread). It never takes focus and lets
//! clicks through. The hook thread hands it a `View` with `publish`; the box
//! finds the text cursor when a composition starts, then repaints. It exists only
//! while a pair that composes is active.
//!
//! Layout:
//!   明日の meeting は 10時 からです。      words; unsure ones dotted-underlined,
//!   ashitanomeetingha10jikaradesu.       the focused one highlighted;
//!   1 昨日  2 機能 ...                   typed keys in grey; candidate list

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, PoisonError};

use jpk_compose::View;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen, CreateSolidBrush, DeleteDC,
    DeleteObject, EndPaint, FillRect, GetDC, GetMonitorInfoW, GetTextExtentPoint32W, InvalidateRect, LineTo,
    MonitorFromPoint, MoveToEx, ReleaseDC, RoundRect, SelectObject, SetBkMode, SetTextColor, TextOutW,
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

use crate::{caret, focus};

/// A new view is waiting.
const WM_APP_VIEW: u32 = 0x8000 + 10; // WM_APP + 10
/// The text cursor moved while the box is open.
const WM_APP_MOVED: u32 = 0x8000 + 11; // WM_APP + 11
/// Gives the app time to insert the text before we look for its cursor.
const TIMER_MOVED: usize = 1;
const MOVED_DELAY_MS: u32 = 100;

static HWND_OVERLAY: AtomicIsize = AtomicIsize::new(0);
/// The newest view the window has not taken yet; inner `None` = close the box.
/// Held only to move a value in or out, so the hook never waits for it.
static PENDING: Mutex<Option<Option<View>>> = Mutex::new(None);
/// A composition ended since the window last looked, so the next one needs the
/// text cursor found again even if the window never saw the box closed.
static ENDED: AtomicBool = AtomicBool::new(false);

struct Ui {
    view: Option<View>,
    /// Where the text cursor is, found once per composition.
    anchor: Option<RECT>,
    scale: f32,
    fonts: Option<(f32, HFONT, HFONT, HFONT)>,
}

thread_local! {
    static UI: RefCell<Ui> = const { RefCell::new(Ui { view: None, anchor: None, scale: 1.0, fonts: None }) };
}

/// Called from the hook thread: hand over the new view (None = close).
pub fn publish(view: Option<View>) {
    let h = HWND_OVERLAY.load(Ordering::Relaxed);
    if h == 0 {
        return;
    }
    if view.is_none() {
        ENDED.store(true, Ordering::Relaxed);
    }
    let replaced = PENDING.lock().unwrap_or_else(PoisonError::into_inner).replace(view);
    // Otherwise a message for it is already on the way.
    if replaced.is_none() {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), WM_APP_VIEW, WPARAM(0), LPARAM(0));
        }
    }
}

/// Called from the hook thread: text was sent to the app while the box stays
/// open, so it must follow the text cursor.
pub fn cursor_moved() {
    let h = HWND_OVERLAY.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), WM_APP_MOVED, WPARAM(0), LPARAM(0));
        }
    }
}

/// Destroy the box and everything it holds.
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
        ui.view = None;
        ui.anchor = None;
        delete_fonts(&mut ui);
    });
}

/// Create the (hidden) box, if it doesn't exist yet.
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
        // `publish` posts nothing while an old view is still waiting.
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
const ENGLISH: (u8, u8, u8) = (25, 80, 160);
const UNSURE: (u8, u8, u8) = (224, 123, 0);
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
    if let Some((_, a, b, c)) = ui.fonts.take() {
        for font in [a, b, c] {
            unsafe {
                let _ = DeleteObject(font);
            }
        }
    }
}

/// (main, small, list) fonts for the current scale, created once per scale.
fn fonts(ui: &mut Ui) -> (HFONT, HFONT, HFONT) {
    if ui.fonts.map(|f| f.0) != Some(ui.scale) {
        delete_fonts(ui);
        unsafe {
            let s = ui.scale;
            ui.fonts = Some((s, make_font(20.0 * s), make_font(12.5 * s), make_font(17.0 * s)));
        }
    }
    let f = ui.fonts.unwrap();
    (f.1, f.2, f.3)
}

/// Measure (and, if `paint`, draw) the view. Returns the box size.
unsafe fn render(hdc: HDC, view: &View, scale: f32, f: (HFONT, HFONT, HFONT), paint: bool) -> SIZE {
    let pad = (10.0 * scale) as i32;
    let gap = (3.0 * scale) as i32;
    let (main, small, list_font) = f;
    SetBkMode(hdc, TRANSPARENT);

    // Line 1: the words.
    SelectObject(hdc, main);
    let space_w = text_size(hdc, " ").cx;
    let line_h = text_size(hdc, "あA").cy;
    let mut x = pad;
    let y = pad;
    for (i, wd) in view.words.iter().enumerate() {
        if wd.space_before {
            x += space_w;
        }
        let sz = text_size(hdc, &wd.text);
        if paint {
            if view.focus == Some(i) {
                let r = RECT { left: x - 2, top: y - 1, right: x + sz.cx + 2, bottom: y + line_h + 1 };
                let br = CreateSolidBrush(rgb(FOCUS_BG.0, FOCUS_BG.1, FOCUS_BG.2));
                FillRect(hdc, &r, br);
                let _ = DeleteObject(br);
            }
            let c = if wd.english { ENGLISH } else { TEXT };
            SetTextColor(hdc, rgb(c.0, c.1, c.2));
            let _ = TextOutW(hdc, x, y, &wide(&wd.text));
            if wd.unsure {
                let pen = CreatePen(PS_SOLID, (2.0 * scale).max(1.0) as i32, rgb(UNSURE.0, UNSURE.1, UNSURE.2));
                let old = SelectObject(hdc, pen);
                let uy = y + line_h + (1.0 * scale) as i32;
                let step = (4.0 * scale).max(3.0) as i32;
                let mut ux = x;
                while ux < x + sz.cx {
                    let _ = MoveToEx(hdc, ux, uy, None);
                    let _ = LineTo(hdc, (ux + step / 2).min(x + sz.cx), uy);
                    ux += step;
                }
                SelectObject(hdc, old);
                let _ = DeleteObject(pen);
            }
        }
        x += sz.cx;
    }
    let mut width = x + pad;
    let mut yy = y + line_h + gap * 2;

    // Line 2: the typed keys, and a short hint.
    SelectObject(hdc, small);
    let hint = if view.list.is_some() { "↑↓ choose · Enter pick · Esc close" } else { "Enter insert · Tab choices · Shift+Space other language · Esc cancel" };
    let typed_sz = text_size(hdc, &view.typed);
    let hint_sz = text_size(hdc, hint);
    if paint {
        SetTextColor(hdc, rgb(GREY.0, GREY.1, GREY.2));
        let _ = TextOutW(hdc, pad, yy, &wide(&view.typed));
    }
    let hint_x = pad + typed_sz.cx + (16.0 * scale) as i32;
    if paint {
        SetTextColor(hdc, rgb(175, 175, 175));
        let _ = TextOutW(hdc, hint_x.max(width - pad - hint_sz.cx), yy, &wide(hint));
    }
    width = width.max(hint_x + hint_sz.cx + pad);
    yy += typed_sz.cy.max(hint_sz.cy);

    // Candidate list.
    if let Some(list) = &view.list {
        yy += gap * 2;
        SelectObject(hdc, list_font);
        let row_h = text_size(hdc, "あA").cy + gap * 2;
        for (i, item) in list.items.iter().enumerate() {
            let label = if i == 0 { format!("{}  {}   (now)", i + 1, item) } else { format!("{}  {}", i + 1, item) };
            let sz = text_size(hdc, &label);
            if paint {
                if i == list.selected {
                    let r = RECT { left: pad - 4, top: yy, right: (pad + sz.cx + 8).max(width - pad + 4), bottom: yy + row_h };
                    let br = CreateSolidBrush(rgb(FOCUS_BG.0, FOCUS_BG.1, FOCUS_BG.2));
                    FillRect(hdc, &r, br);
                    let _ = DeleteObject(br);
                }
                SetTextColor(hdc, rgb(TEXT.0, TEXT.1, TEXT.2));
                let _ = TextOutW(hdc, pad, yy + gap, &wide(&label));
            }
            width = width.max(pad + sz.cx + pad + 8);
            yy += row_h;
        }
    }
    SIZE { cx: width.max((140.0 * scale) as i32), cy: yy + pad }
}

/// Size and place the box under (or above) the text cursor, inside the monitor.
unsafe fn place(hwnd: HWND, ui: &mut Ui) {
    let Some(view) = ui.view.clone() else { return };
    let Some(anchor) = ui.anchor else { return };
    let pt = POINT { x: anchor.left, y: anchor.bottom };
    let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
    let (mut dx, mut dy) = (96u32, 96u32);
    let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    ui.scale = dx as f32 / 96.0;
    let f = fonts(ui);
    let hdc = GetDC(hwnd);
    let size = render(hdc, &view, ui.scale, f, false);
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
        let Some(view) = ui.view.clone() else { return };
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
        render(mem, &view, scale, f, true);
        let _ = BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
    });
    let _ = EndPaint(hwnd, &ps);
}

/// Show the waiting view, or close the box.
unsafe fn show_pending(hwnd: HWND) {
    if ENDED.swap(false, Ordering::Relaxed) {
        UI.with(|u| u.borrow_mut().anchor = None);
    }
    // New composition: find the text cursor once (the app's text doesn't move
    // while we compose). Done before anything is borrowed or taken: the lookup
    // waits for another process, and this window can get messages meanwhile.
    let opening = matches!(*PENDING.lock().unwrap_or_else(PoisonError::into_inner), Some(Some(_)));
    let starting = opening && UI.with(|u| u.borrow().anchor.is_none());
    if starting && focus::check_now() {
        // Show nothing: the hook drops what was typed and stays out of the way.
        // Taken all the same, or `publish` would think a message is on its way.
        PENDING.lock().unwrap_or_else(PoisonError::into_inner).take();
        crate::hook::reset_engine();
        return;
    }
    let found = starting.then(caret::locate);
    let pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner).take();
    let Some(view) = pending else { return };
    UI.with(|u| {
        let mut ui = u.borrow_mut();
        ui.view = view;
        if ui.view.is_some() {
            ui.anchor = ui.anchor.or(found);
            place(hwnd, &mut ui);
        } else {
            ui.anchor = None;
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_VIEW => {
            show_pending(hwnd);
            LRESULT(0)
        }
        WM_APP_MOVED => {
            SetTimer(hwnd, TIMER_MOVED, MOVED_DELAY_MS, None);
            LRESULT(0)
        }
        WM_TIMER => {
            let _ = KillTimer(hwnd, TIMER_MOVED);
            let anchor = caret::locate(); // before borrowing, as in `show_pending`
            UI.with(|u| {
                let mut ui = u.borrow_mut();
                if ui.view.is_some() {
                    ui.anchor = Some(anchor);
                    place(hwnd, &mut ui);
                }
            });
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
