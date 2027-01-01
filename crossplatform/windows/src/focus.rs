//! focus.rs
//! Is the focused field a password box? Watched only while a pair that composes
//! is active: there every key must go to the app as typed, with no choice list
//! and nothing learned.
//!
//! Runs on the window thread, because the accessibility call goes to another
//! process. The hook only reads the flag. A field that doesn't answer counts as
//! normal text: many ordinary apps don't, and the alternative would be not being
//! able to type Japanese or Korean there.
//!
//! It also tells the hook when the focus goes to another field, however that
//! happened: a correction must not delete characters there.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{IUnknown, Interface, VARIANT};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Variant::{VariantChangeType, VAR_CHANGE_FLAGS, VT_UNKNOWN};
use windows::Win32::UI::Accessibility::{
    AccessibleObjectFromEvent, AccessibleObjectFromWindow, IAccessible, SetWinEventHook,
    UnhookWinEvent, HWINEVENTHOOK,
};
use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
use windows::Win32::UI::WindowsAndMessaging::{
    GetGUIThreadInfo, GetWindowThreadProcessId, IsChild, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_IME_CONTROL, EVENT_OBJECT_FOCUS, GUITHREADINFO, OBJID_CLIENT, STATE_SYSTEM_PROTECTED,
    WINEVENT_OUTOFCONTEXT,
};

static PASSWORD_FOCUS: AtomicBool = AtomicBool::new(false);

/// What a focus event was about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Place {
    window: isize,
    object: i32,
    child: i32,
}

impl Place {
    /// A window as a whole, not one of the fields drawn inside it.
    fn is_window(&self) -> bool {
        self.object == OBJID_CLIENT.0 && self.child == 0
    }

    /// Whether the focus left `self` for another field when an event names `new`.
    /// `nested`: one of the two windows is inside the other, or they are the same.
    fn left_for(&self, new: &Place, nested: bool) -> bool {
        // A browser reports its window and then the field in it, sometimes long
        // after: only once something asks about its content.
        let same_spot = nested && self.is_window() != new.is_window();
        self != new && !same_spot
    }
}

/// Take in an event about `new`. Returns whether the focus moved, and what to
/// remember. Events can finish out of order: an older one may still tell of a
/// move, but never replaces what a newer one said.
fn follow(last: Option<(u32, Place)>, check: u32, new: Place, nested: bool) -> (bool, (u32, Place)) {
    let Some((newest, place)) = last else { return (false, (check, new)) };
    let older = newest.wrapping_sub(check) < u32::MAX / 2;
    // The field says more than the window around it.
    let vaguer = nested && new.is_window() && !place.is_window();
    (place.left_for(&new, nested), if older || vaguer { (newest, place) } else { (check, new) })
}

thread_local! {
    /// Counts checks. Each waits for another process, and a newer one can run
    /// and finish meanwhile; the older answer must not replace it.
    static CHECKS: Cell<u32> = const { Cell::new(0) };
    /// Where the focus was at the newest event, and the number of its check.
    static LAST: Cell<Option<(u32, Place)>> = const { Cell::new(None) };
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
    LAST.set(None);
    PASSWORD_FOCUS.store(false, Ordering::Relaxed);
}

unsafe extern "system" fn on_focus(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _: u32,
    time: u32,
) {
    let check = begin_check();
    let mut acc: Option<IAccessible> = None;
    let mut child = VARIANT::default();
    if AccessibleObjectFromEvent(hwnd, id_object as u32, id_child as u32, &mut acc, &mut child).is_err() {
        acc = None;
    }
    let password = acc.as_ref().is_some_and(|a| protected(a, &child));
    let choice = acc.as_ref().is_some_and(|a| is_choice(a, &child));
    if WATCH.get().is_invalid() {
        return; // no longer watching
    }
    if choice && !password {
        return; // still in the field the suggestions are for, password or not
    }
    let new = Place { window: hwnd.0 as isize, object: id_object, child: id_child };
    let nested = LAST.get().is_some_and(|(_, last)| {
        let old = HWND(last.window as *mut c_void);
        old == hwnd || IsChild(old, hwnd).as_bool() || IsChild(hwnd, old).as_bool()
    });
    let (moved, last) = follow(LAST.get(), check, new, nested);
    LAST.set(Some(last));
    if moved {
        crate::hook::focus_moved(time);
    }
    let password = if check == CHECKS.get() {
        PASSWORD_FOCUS.store(password, Ordering::Relaxed);
        password
    } else {
        // Another check ran meanwhile, maybe only about a suggestion or the
        // window around the field: ask again rather than drop a yes.
        password && check_now()
    };
    if password {
        // Drop a composition now, before a key reaches the password field.
        crate::hook::reset_engine();
    }
}

/// An entry of a list or menu. Editors report the highlighted suggestion as the
/// focus while the user goes on typing.
unsafe fn is_choice(acc: &IAccessible, child: &VARIANT) -> bool {
    const LIST: i32 = 33;
    const LIST_ITEM: i32 = 34;
    const MENU_POPUP: i32 = 11;
    const MENU_ITEM: i32 = 12;
    const OUTLINE_ITEM: i32 = 36;
    acc.get_accRole(child)
        .ok()
        .and_then(|role| i32::try_from(&role).ok())
        .is_some_and(|role| [LIST, LIST_ITEM, MENU_POPUP, MENU_ITEM, OUTLINE_ITEM].contains(&role))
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

/// Whether Windows' own Korean keyboard is on and set to Hangul in the app in
/// front. It would compose the same keys again.
pub fn korean_ime_composes() -> bool {
    const KOREAN: usize = 0x12; // LANG_KOREAN, the low 10 bits of a language id
    const GET_MODE: usize = 0x0001; // IMC_GETCONVERSIONMODE
    const HANGUL: usize = 0x0001; // IME_CMODE_NATIVE
    unsafe {
        let mut gti = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if GetGUIThreadInfo(0, &mut gti).is_err() {
            return false;
        }
        let window = if gti.hwndFocus.is_invalid() { gti.hwndActive } else { gti.hwndFocus };
        let layout = GetKeyboardLayout(GetWindowThreadProcessId(window, None));
        if layout.0 as usize & 0x3FF != KOREAN {
            return false;
        }
        let ime = ImmGetDefaultIMEWnd(window);
        let mut mode = 0;
        // An app that hangs must not hang us.
        !ime.is_invalid()
            && SendMessageTimeoutW(ime, WM_IME_CONTROL, WPARAM(GET_MODE), LPARAM(0), SMTO_ABORTIFHUNG, 100, Some(&mut mode)).0 != 0
            && mode & HANGUL != 0
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_another_field_counts_as_a_move() {
        let window = |window| Place { window, object: OBJID_CLIENT.0, child: 0 };
        let field = |window, child| Place { window, object: OBJID_CLIENT.0, child };
        assert!(!field(1, -5).left_for(&field(1, -5), true));
        assert!(field(1, -5).left_for(&field(1, -6), true));
        assert!(window(1).left_for(&window(2), false));
        assert!(window(1).left_for(&window(2), true)); // two controls, one in the other
        // A browser naming the field that had the focus all along.
        assert!(!window(1).left_for(&field(2, -5), true));
        assert!(!field(2, -5).left_for(&window(1), true));
        assert!(field(2, -5).left_for(&window(3), false));
    }

    #[test]
    fn events_may_finish_out_of_order() {
        let window = Place { window: 1, object: OBJID_CLIENT.0, child: 0 };
        let [a, b, c] = [-5, -6, -7].map(|child| Place { child, ..window });
        assert_eq!(follow(None, 1, a, false), (false, (1, a)));
        assert_eq!(follow(Some((1, a)), 2, b, true), (true, (2, b)));
        // The window around the field does not replace the field ...
        assert_eq!(follow(Some((1, a)), 3, window, true), (false, (1, a)));
        // ... so a field whose event it overtook still counts as a move.
        assert_eq!(follow(Some((1, a)), 2, b, true), (true, (2, b)));
        // Overtaken by a newer field: a move too, but the newer one is kept.
        assert_eq!(follow(Some((3, c)), 2, b, true), (true, (3, c)));
        assert_eq!(follow(Some((u32::MAX, a)), 0, b, true), (true, (0, b)));
    }
}
