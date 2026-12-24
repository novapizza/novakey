//! caret.rs
//! Where is the text cursor? Window thread only: the MSAA call goes to another
//! process and may be slow, so it must never run in a hook.
//!
//! 1. Win32 caret (`GetGUIThreadInfo`): classic edit controls, Notepad, many
//!    older apps.
//! 2. MSAA caret object (`OBJID_CARET`): Chrome, Edge and Electron apps expose
//!    it for screen magnifiers; also Office.
//! 3. Fallback: bottom centre of the active window, where chat apps put their
//!    message box.

use std::ffi::c_void;

use windows::core::{Interface, VARIANT};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetGUIThreadInfo, GetWindowRect, GetWindowThreadProcessId, GUITHREADINFO,
    OBJID_CARET,
};

/// Screen rectangle of the text cursor, or of the fallback spot.
pub fn locate() -> RECT {
    unsafe {
        let fg = GetForegroundWindow();
        let tid = GetWindowThreadProcessId(fg, None);
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let have_gti = GetGUIThreadInfo(tid, &mut gti).is_ok();

        if have_gti && !gti.hwndCaret.is_invalid() && gti.rcCaret != RECT::default() {
            let r = gti.rcCaret;
            let mut a = POINT { x: r.left, y: r.top };
            let mut b = POINT { x: r.right, y: r.bottom };
            let _ = ClientToScreen(gti.hwndCaret, &mut a);
            let _ = ClientToScreen(gti.hwndCaret, &mut b);
            return RECT { left: a.x, top: a.y, right: b.x.max(a.x + 1), bottom: b.y };
        }

        let target = if have_gti && !gti.hwndFocus.is_invalid() { gti.hwndFocus } else { fg };
        if let Some(r) = msaa_caret(target) {
            return r;
        }

        let mut wr = RECT::default();
        let _ = GetWindowRect(fg, &mut wr);
        let x = wr.left + (wr.right - wr.left) / 2 - 200;
        let y = wr.bottom - 170;
        RECT { left: x, top: y, right: x + 1, bottom: y + 1 }
    }
}

unsafe fn msaa_caret(hwnd: HWND) -> Option<RECT> {
    let mut p: *mut c_void = std::ptr::null_mut();
    AccessibleObjectFromWindow(hwnd, OBJID_CARET.0 as u32, &IAccessible::IID, &mut p).ok()?;
    if p.is_null() {
        return None;
    }
    let acc = IAccessible::from_raw(p);
    let (mut l, mut t, mut w, mut h) = (0i32, 0i32, 0i32, 0i32);
    acc.accLocation(&mut l, &mut t, &mut w, &mut h, &VARIANT::from(0i32)).ok()?;
    // An object with no size at (0,0) means "no caret".
    if (w == 0 && h == 0 && l == 0 && t == 0) || h < 0 {
        return None;
    }
    Some(RECT { left: l, top: t, right: l + w.max(1), bottom: t + h.max(1) })
}
