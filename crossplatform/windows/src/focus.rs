//! focus.rs
//! Is the focused field a password box? Watched only while a pair that composes
//! is active: there every key must go straight to the app, with no floating box
//! and nothing learned.
//!
//! Runs on the window thread, because the accessibility call goes to another
//! process. The hook only reads the flag. A field that doesn't answer counts as
//! normal text: many ordinary apps don't, and the alternative would be not being
//! able to type Japanese there.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{IUnknown, Interface, VARIANT};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Variant::{VariantChangeType, VAR_CHANGE_FLAGS, VT_UNKNOWN};
use windows::Win32::UI::Accessibility::{
    AccessibleObjectFromEvent, AccessibleObjectFromWindow, IAccessible, SetWinEventHook,
    UnhookWinEvent, HWINEVENTHOOK,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetGUIThreadInfo, EVENT_OBJECT_FOCUS, GUITHREADINFO, OBJID_CLIENT, STATE_SYSTEM_PROTECTED,
    WINEVENT_OUTOFCONTEXT,
};

static PASSWORD_FOCUS: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Counts checks. Each waits for another process, and a newer one can run
    /// and finish meanwhile; the older answer must not replace it.
    static CHECKS: Cell<u32> = const { Cell::new(0) };
    static WATCH: Cell<HWINEVENTHOOK> = const { Cell::new(HWINEVENTHOOK(std::ptr::null_mut())) };
}

fn begin_check() -> u32 {
    CHECKS.set(CHECKS.get().wrapping_add(1));
    CHECKS.get()
}

pub fn in_password_field() -> bool {
    PASSWORD_FOCUS.load(Ordering::Relaxed)
}

/// Start watching the focus, beginning with the field that has it now.
pub fn watch() {
    if !WATCH.get().is_invalid() {
        return;
    }
    unsafe {
        // For the accessibility calls here and in caret.rs.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        WATCH.set(SetWinEventHook(
            EVENT_OBJECT_FOCUS,
            EVENT_OBJECT_FOCUS,
            None,
            Some(on_focus),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        ));
    }
    check_now();
}

pub fn unwatch() {
    let hook = WATCH.replace(HWINEVENTHOOK::default());
    if !hook.is_invalid() {
        unsafe {
            let _ = UnhookWinEvent(hook);
        }
    }
    begin_check(); // an event still being looked up must not set the flag later
    PASSWORD_FOCUS.store(false, Ordering::Relaxed);
}

unsafe extern "system" fn on_focus(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _: u32,
    _: u32,
) {
    let check = begin_check();
    let mut acc: Option<IAccessible> = None;
    let mut child = VARIANT::default();
    let password =
        AccessibleObjectFromEvent(hwnd, id_object as u32, id_child as u32, &mut acc, &mut child)
            .is_ok()
            && acc.is_some_and(|a| protected(&a, &child));
    if check != CHECKS.get() {
        return;
    }
    PASSWORD_FOCUS.store(password, Ordering::Relaxed);
    if password {
        // Drop a composition now, before a key reaches the password field.
        crate::hook::reset_engine();
    }
}

unsafe fn protected(acc: &IAccessible, child: &VARIANT) -> bool {
    acc.get_accState(child)
        .ok()
        .and_then(|s| i32::try_from(&s).ok())
        .is_some_and(|s| s as u32 & STATE_SYSTEM_PROTECTED != 0)
}

/// Ask whether the focused field is a password box now, instead of waiting for a
/// focus event: there is none for a field focused before we watched, and a
/// browser may not send any until something asks about its content.
pub fn check_now() -> bool {
    let before = CHECKS.get();
    let password = unsafe { focused_is_password() } == Some(true);
    if before != CHECKS.get() {
        // A focus event was handled while we asked. It may be about a newer field,
        // or only about the window around this one, so a yes from either counts.
        // Ours is not stored: if it is out of date, the next check is not.
        return password || in_password_field();
    }
    if password {
        // Only a definite yes outranks a focus event still being looked up. "No"
        // or no answer must not make it drop a yes of its own.
        begin_check();
        PASSWORD_FOCUS.store(true, Ordering::Relaxed);
    }
    password
}

unsafe fn focused_is_password() -> Option<bool> {
    let mut gti = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    GetGUIThreadInfo(0, &mut gti).ok()?; // 0: the foreground thread
    let mut p: *mut c_void = std::ptr::null_mut();
    AccessibleObjectFromWindow(gti.hwndFocus, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut p).ok()?;
    if p.is_null() {
        return None;
    }
    let window = IAccessible::from_raw(p);
    let itself = VARIANT::from(0i32);
    if protected(&window, &itself) {
        return Some(true);
    }
    // A browser has one window for many fields and names the focused one: by
    // number, or as an object (VT_DISPATCH, which only converts via VT_UNKNOWN).
    let focus = window.accFocus().ok()?;
    let mut object = VARIANT::default();
    if VariantChangeType(&mut object, &focus, VAR_CHANGE_FLAGS(0), VT_UNKNOWN).is_ok() {
        let field: IAccessible = IUnknown::try_from(&object).ok()?.cast().ok()?;
        return Some(protected(&field, &itself));
    }
    Some(protected(&window, &focus))
}
