//! tray.rs
//! System-tray icon (`Shell_NotifyIcon`) and its right-click context menu.

use std::cell::Cell;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, LoadIconW,
    SetForegroundWindow, TrackPopupMenu, HICON, HMENU, IDI_APPLICATION, MF_CHECKED, MF_POPUP,
    MF_SEPARATOR, MF_STRING, MF_UNCHECKED, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON,
};

use crate::badge;
use crate::pairs::PairId;

/// Resource id of the embedded application icon (see build.rs).
pub const APP_ICON_ID: u16 = 1;

/// Resource id of the "Vietnamese ON" tray icon variant (see build.rs).
pub const APP_ICON_V_ID: u16 = 2;

/// Callback message the tray icon posts to our window (WM_APP + n).
pub const WM_TRAY: u32 = 0x0400 + 1; // WM_APP + 1

/// Menu command IDs (arrive via WM_COMMAND).
pub const CMD_TOGGLE: usize = 1;
pub const CMD_AUTOSTART: usize = 2;
pub const CMD_STEP: usize = 3;
pub const CMD_AUTOCOMPLETE: usize = 4;
pub const CMD_QUIT: usize = 5;
pub const CMD_SETTINGS: usize = 6;
pub const CMD_PLAYSOUND: usize = 7;
pub const CMD_QUICKVN: usize = 8;
pub const CMD_DEFERRED: usize = 9;
pub const CMD_UPDATE: usize = 10;
/// Turn NovaKey on/off in the app that was in front before the menu opened.
pub const CMD_APP_TOGGLE: usize = 11;
/// The Settings window edited the per-app rules; re-evaluate the current app.
pub const CMD_APPS_CHANGED: usize = 12;
/// Turn abbreviation expansion on/off (from the Settings window).
pub const CMD_ABBREVIATIONS: usize = 13;
/// Switch to the pair `PairId::from_u32(id - CMD_PAIR_FIRST)`.
pub const CMD_PAIR_FIRST: usize = 20;

const TRAY_UID: u32 = 1;

/// Load an embedded icon by resource id. Falls back to the default Windows
/// application icon if it can't be found.
fn load_icon(id: u16) -> HICON {
    unsafe {
        if let Ok(hmod) = GetModuleHandleW(None) {
            // MAKEINTRESOURCE: a numeric resource id passed as a PCWSTR.
            let name = PCWSTR(id as usize as *const u16);
            if let Ok(icon) = LoadIconW(HINSTANCE(hmod.0), name) {
                if !icon.is_invalid() {
                    return icon;
                }
            }
        }
        LoadIconW(HINSTANCE::default(), IDI_APPLICATION).unwrap_or_default()
    }
}

/// The default NovaKey application icon (resource id 1). Used for the window
/// class and as the "Vietnamese OFF" tray icon.
pub fn app_icon() -> HICON {
    load_icon(APP_ICON_ID)
}

thread_local! {
    /// The badge icon currently handed to the shell. Kept alive until the next
    /// update replaces it, then destroyed — the shell copies the bitmap on
    /// NIM_ADD/NIM_MODIFY, but freeing it before the call returns is unsafe.
    static LIVE_BADGE: Cell<isize> = const { Cell::new(0) };
}

/// Pick the tray icon for the current state: a freshly drawn badge for the
/// active pair (`None`: an "E", typing plain English). The bool is true when
/// we own the handle (drawn at runtime); false means it's a shared resource
/// icon fallback, which must never be destroyed.
fn tray_icon(pair: Option<PairId>) -> (HICON, bool) {
    match badge::create(pair) {
        Some(icon) => (icon, true),
        None => (
            load_icon(if pair.is_some() { APP_ICON_V_ID } else { APP_ICON_ID }),
            false,
        ),
    }
}

/// Remember the badge we just published and release the one it replaced.
fn retire_previous_badge(current: isize) {
    LIVE_BADGE.with(|slot| {
        let prev = slot.replace(current);
        if prev != 0 && prev != current {
            unsafe {
                let _ = DestroyIcon(HICON(prev as *mut _));
            }
        }
    });
}

fn base_data(hwnd: HWND, pair: Option<PairId>) -> (NOTIFYICONDATAW, isize) {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        ..Default::default()
    };
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    let (icon, owned) = tray_icon(pair);
    data.hIcon = icon;
    (data, if owned { icon.0 as isize } else { 0 })
}

fn set_tip(data: &mut NOTIFYICONDATAW, tip: &str) {
    for (i, u) in tip.encode_utf16().take(data.szTip.len() - 1).enumerate() {
        data.szTip[i] = u;
    }
}

/// What the tray shows: the effective language and, when the per-app rules
/// pause NovaKey in the current app, which app that is.
pub struct TrayState<'a> {
    /// The active pair.
    pub pair: PairId,
    /// Whether it is actually working right now.
    pub on: bool,
    /// The toggle hotkey description, for the tooltip.
    pub hotkey: &'a str,
    /// Set while the data for a pair is downloaded: its name and percent done.
    pub downloading: Option<(PairId, u32)>,
    /// Set when the pair is on but paused in this app by the per-app rules.
    pub paused_in: Option<&'a str>,
}

/// Add the tray icon. Returns false if the shell refused it — typically at
/// sign-in, when NovaKey starts before the taskbar's notification area exists.
pub fn add(hwnd: HWND, state: &TrayState) -> bool {
    let (mut data, owned) = base_data(hwnd, state.on.then_some(state.pair));
    set_tip(&mut data, &tip_for(state));
    let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data).as_bool() };
    retire_previous_badge(owned);
    ok
}

/// Update the tooltip and icon to reflect the current on/off state and hotkey.
pub fn update(hwnd: HWND, state: &TrayState) {
    let (mut data, owned) = base_data(hwnd, state.on.then_some(state.pair));
    set_tip(&mut data, &tip_for(state));
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
    }
    retire_previous_badge(owned);
}

/// Show `text` in a notification that goes away by itself.
pub fn announce(hwnd: HWND, text: &str) {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        uFlags: NIF_INFO,
        ..Default::default()
    };
    let last = data.szInfo.len() - 1;
    for (to, unit) in data.szInfo[..last].iter_mut().zip(text.encode_utf16()) {
        *to = unit;
    }
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}

/// Remove the tray icon (on quit).
pub fn remove(hwnd: HWND) {
    let data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    }
    retire_previous_badge(0);
}

fn tip_for(state: &TrayState) -> String {
    let hotkey = state.hotkey;
    if let Some((pair, percent)) = state.downloading {
        return format!("NovaKey — downloading {}: {percent}%", pair.name());
    }
    if let Some(app) = state.paused_in {
        return format!("NovaKey — paused in {app} ({hotkey})");
    }
    let on = if state.on { "ON" } else { "OFF" };
    format!("NovaKey — {} {on} ({hotkey})", state.pair.language())
}

/// Show the right-click context menu. Selecting an item posts WM_COMMAND to hwnd.
/// `app` is the app the user was in and whether NovaKey is allowed there.
pub fn show_menu(
    hwnd: HWND,
    pair: PairId,
    enabled: bool,
    app: Option<(&str, bool)>,
    autostart: bool,
    step: bool,
    fix_autocomplete: bool,
) {
    unsafe {
        let menu: HMENU = match CreatePopupMenu() {
            Ok(m) => m,
            Err(_) => return,
        };

        let check = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };

        let _ = AppendMenuW(menu, MF_STRING | check(enabled), CMD_TOGGLE, w(&format!("{} input", pair.language())));
        if let Some((name, allowed)) = app {
            let label = format!("{} in {name}", pair.language());
            let _ = AppendMenuW(menu, MF_STRING | check(allowed), CMD_APP_TOGGLE, w(&label));
        }
        if let Ok(pairs) = CreatePopupMenu() {
            for p in PairId::ALL {
                let id = CMD_PAIR_FIRST + p.to_u32() as usize;
                let _ = AppendMenuW(pairs, MF_STRING | check(p == pair), id, w(p.name()));
            }
            // Destroyed together with `menu`.
            let _ = AppendMenuW(menu, MF_POPUP, pairs.0 as usize, w("Languages"));
        }
        let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS, w("Settings…"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING | check(autostart), CMD_AUTOSTART, w("Start with Windows"));
        let _ = AppendMenuW(menu, MF_STRING | check(step), CMD_STEP, w("Compatibility (step-by-step) mode"));
        let _ = AppendMenuW(menu, MF_STRING | check(fix_autocomplete), CMD_AUTOCOMPLETE, w("Fix browser URL autocomplete"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_UPDATE, w("Check for Updates…"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w("Quit NovaKey"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu closes when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
    }
}

/// Build a NUL-terminated wide string and hand out a PCWSTR into a leaked buffer.
/// Menu labels live for the whole process, so a small deliberate leak is fine.
fn w(s: &str) -> PCWSTR {
    let v: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    let boxed = v.into_boxed_slice();
    let ptr = boxed.as_ptr();
    std::mem::forget(boxed);
    PCWSTR(ptr)
}

// Silence unused-import warnings when only some WPARAM/LPARAM paths are used.
#[allow(dead_code)]
fn _touch(_: WPARAM, _: LPARAM) {}
