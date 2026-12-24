//! hook.rs
//! The hook thread: owns the engine, installs the WH_KEYBOARD_LL / WH_MOUSE_LL
//! hooks and runs the message loop their callbacks are delivered to.
//!
//! The callbacks must never block (a >300 ms stall makes Windows silently drop
//! the hook), so they do no I/O or logging and take no locks. Having their own
//! thread keeps slow work on the window thread from stalling them too.
//!
//! Other threads never touch the engine. Simple on/off state is in atomics;
//! everything else goes through `COMMANDS`, which the callbacks empty before
//! they look at a key. So a change sent before a keystroke always applies to
//! it, which messages posted to the thread would not guarantee: Windows
//! delivers hook callbacks ahead of posted messages.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetLastInputInfo, LASTINPUTINFO, VK_CAPITAL, VK_CONTROL,
    VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, PeekMessageW, PostThreadMessageW, SetTimer, SetWindowsHookExW,
    UnhookWindowsHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_TIMER,
};

use novakey_core::{Abbreviations, EngineResult, KeyClass, TelexEngine, WordTracker};

use crate::hotkey::ComboWatcher;
use crate::pairs::ActivePair;
use crate::sender::{self, NOVAKEY_MAGIC};
use crate::vk;

/// How often the hook thread checks that its hooks are still installed.
const HOOK_WATCHDOG_MS: u32 = 3_000;
/// Input the hooks haven't seen for this long means Windows dropped them.
const HOOK_STALE_MS: u32 = 1_500;

/// A change to the hook thread's state, sent from another thread.
enum Command {
    /// Forget the word being composed.
    Reset,
    QuickVietnamese(bool),
    DeferredDiacritics(bool),
    /// Watch for this modifier-only toggle shortcut (0 disables it).
    ModCombo(u32),
    Abbreviations(Abbreviations),
}

/// The command queue. The hook thread takes the receiver when it starts;
/// commands sent before that wait for it.
static COMMANDS: LazyLock<(Sender<Command>, Mutex<Option<Receiver<Command>>>)> =
    LazyLock::new(|| {
        let (tx, rx) = mpsc::channel();
        (tx, Mutex::new(Some(rx)))
    });

fn send(command: Command) {
    // Fails only once the hook thread has exited, when nothing is left to change.
    let _ = COMMANDS.0.send(command);
}

/// Everything the callbacks work on. Lives on the hook thread only.
struct HookState {
    pair: ActivePair,
    /// Watches for a modifier-only toggle shortcut (e.g. Ctrl+Shift), which
    /// `RegisterHotKey` cannot express.
    combo: ComboWatcher,
    abbreviations: Abbreviations,
    /// The word being typed, for abbreviations: whether it started at a clean
    /// boundary, and its letters while Vietnamese composition is off.
    word: WordTracker,
}

impl HookState {
    fn new() -> HookState {
        HookState {
            pair: ActivePair::InPlace(TelexEngine::new()),
            combo: ComboWatcher::new(),
            abbreviations: Abbreviations::new(),
            word: WordTracker::new(),
        }
    }

    fn apply(&mut self, command: Command) {
        let ActivePair::InPlace(engine) = &mut self.pair;
        match command {
            Command::Reset => self.reset(),
            Command::QuickVietnamese(on) => engine.set_quick_vietnamese(on),
            Command::DeferredDiacritics(on) => engine.set_deferred_diacritics(on),
            Command::ModCombo(mods) => self.combo.set_combo(mods),
            Command::Abbreviations(table) => self.abbreviations = table,
        }
    }

    /// Apply every queued command, oldest first. Never waits.
    fn drain(&mut self, commands: &Receiver<Command>) {
        while let Ok(command) = commands.try_recv() {
            self.apply(command);
        }
    }

    fn reset(&mut self) {
        let ActivePair::InPlace(engine) = &mut self.pair;
        engine.reset_session();
        self.word.boundary();
    }

    fn process_key(&mut self, key: KeyClass, shift: bool, ctrl: bool, alt: bool) -> EngineResult {
        let ActivePair::InPlace(engine) = &mut self.pair;
        engine.process_key(key, shift, ctrl, alt)
    }

    /// The replacement for the word Tab is ending, if it is an abbreviation
    /// that started at a clean boundary. In Vietnamese the engine knows both
    /// what is on screen and the keys behind it; in English the tracker's
    /// letters are what is on screen.
    fn expand_abbreviation(&mut self, vietnamese: bool) -> Option<EngineResult> {
        if !self.word.is_clean() {
            return None;
        }
        let ActivePair::InPlace(engine) = &mut self.pair;
        let result = if vietnamese {
            engine.expand_abbreviation(&self.abbreviations)
        } else {
            self.word.word().and_then(|word| self.abbreviations.expand_word(word))
        }?;
        if let EngineResult::Restore { text, .. } = &result {
            self.word.expanded(text);
        }
        Some(result)
    }

    /// Feed a keydown to the abbreviation word tracker. `modified`: Ctrl, Alt or
    /// Win is held, so the key is a shortcut rather than typing. A shortcut starts
    /// a fresh word — Ctrl+C, Ctrl+U or Ctrl+L leave a terminal on a clean prompt,
    /// Ctrl+Backspace and Ctrl+arrows land on a word edge — except paste, which
    /// leaves unseen text glued before the caret.
    fn track_word(&mut self, key: KeyClass, shift: bool, modified: bool, vk_code: u32) {
        let w = &mut self.word;
        match key {
            _ if modified && vk_code == u32::from(b'V') => w.interrupt(),
            _ if modified => w.boundary(),
            KeyClass::Letter(c) => w.letter(if shift { c.to_ascii_uppercase() } else { c }),
            KeyClass::Backspace => w.backspace(),
            KeyClass::WordBreak if vk_code == VK_SPACE.0 as u32 => w.space(),
            KeyClass::WordBreak if vk::starts_word(vk_code) => w.boundary(),
            _ => w.interrupt(),
        }
    }
}

thread_local! {
    /// The state and its command queue; `None` on every thread but the hook's.
    static STATE: RefCell<Option<(HookState, Receiver<Command>)>> = const { RefCell::new(None) };
}

/// Run `f` on the hook state, with pending commands applied first. `None` off
/// the hook thread. `f` must not send input or call the next hook: either could
/// re-enter a callback while the state is borrowed.
fn with_state<R>(f: impl FnOnce(&mut HookState) -> R) -> Option<R> {
    STATE.with(|s| {
        s.borrow_mut().as_mut().map(|(state, commands)| {
            state.drain(commands);
            f(state)
        })
    })
}

/// The user's abbreviation list, for the editor and Settings. The hook thread
/// works on its own copy and never takes this lock.
static ABBREVIATION_LIST: LazyLock<Mutex<Abbreviations>> =
    LazyLock::new(|| Mutex::new(Abbreviations::new()));

/// Arm the modifier-only toggle shortcut (0 disables it).
pub fn set_mod_combo(mods: u32) {
    send(Command::ModCombo(mods));
}

/// Whether Vietnamese composition is active (toggled from the tray/hotkey).
static ENABLED: AtomicBool = AtomicBool::new(true);
/// Send replacement text one char at a time (compatibility mode).
static STEP_BY_STEP: AtomicBool = AtomicBool::new(false);
/// Whether to defeat browser URL-bar autocomplete with the U+202F prefix trick.
static FIX_AUTOCOMPLETE: AtomicBool = AtomicBool::new(true);
/// Whether the per-app rules (Settings > Apps) allow composition in the
/// current foreground app. Separate from `ENABLED` — the user's V/E choice —
/// so switching apps never changes or persists the language setting.
static APP_ALLOWED: AtomicBool = AtomicBool::new(true);
/// Whether the current foreground app is a web browser (updated on foreground
/// change so the hot keydown path only reads a cheap atomic).
static IS_BROWSER: AtomicBool = AtomicBool::new(false);
/// Timestamp (GetTickCount clock, same as `GetLastInputInfo`) of the last event
/// either hook saw. The watchdog (`check_hooks`) compares it with the system's last
/// input time to detect a hook Windows silently removed.
static LAST_HOOK_TIME: AtomicU32 = AtomicU32::new(0);
/// Whether abbreviations expand (Settings > Abbreviations).
static ABBREVIATIONS_ON: AtomicBool = AtomicBool::new(false);
/// Whether one of NovaKey's own windows has the focus. Abbreviations never
/// expand there, or typing "btw" into the abbreviation editor would expand it.
static IN_OWN_WINDOW: AtomicBool = AtomicBool::new(false);

/// Whether the abbreviation editor's key box has the focus. It takes keys
/// literally — no composition, no abbreviations — so the editor stores exactly
/// the keys the user presses ("omw", not the "ơm" Telex would make of it).
static IN_LITERAL_FIELD: AtomicBool = AtomicBool::new(false);

fn mark_hook_alive(time: u32) {
    LAST_HOOK_TIME.store(time, Ordering::Relaxed);
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    // Starting fresh avoids composing across a mode switch.
    reset_engine();
}

pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn toggle_enabled() -> bool {
    let new = !ENABLED.load(Ordering::Relaxed);
    set_enabled(new);
    new
}

pub fn set_step_by_step(on: bool) {
    STEP_BY_STEP.store(on, Ordering::Relaxed);
}

pub fn set_fix_autocomplete(on: bool) {
    FIX_AUTOCOMPLETE.store(on, Ordering::Relaxed);
}

pub fn is_fix_autocomplete() -> bool {
    FIX_AUTOCOMPLETE.load(Ordering::Relaxed)
}

/// Record whether the per-app rules allow composition in the foreground app.
pub fn set_app_allowed(on: bool) {
    APP_ALLOWED.store(on, Ordering::Relaxed);
}

pub fn is_app_allowed() -> bool {
    APP_ALLOWED.load(Ordering::Relaxed)
}

/// Record whether the foreground app is a browser (called from the foreground
/// WinEvent hook).
pub fn set_is_browser(on: bool) {
    IS_BROWSER.store(on, Ordering::Relaxed);
}

/// Whether the autocomplete-defeating prefix should be applied right now.
fn should_guard_autocomplete() -> bool {
    FIX_AUTOCOMPLETE.load(Ordering::Relaxed) && IS_BROWSER.load(Ordering::Relaxed)
}

/// Record whether one of NovaKey's own windows is in the foreground.
pub fn set_in_own_window(on: bool) {
    IN_OWN_WINDOW.store(on, Ordering::Relaxed);
}

/// Turn abbreviation expansion on or off.
pub fn set_abbreviations_enabled(on: bool) {
    ABBREVIATIONS_ON.store(on, Ordering::Relaxed);
}

/// Replace the abbreviation list.
pub fn set_abbreviations(table: Abbreviations) {
    *ABBREVIATION_LIST.lock().unwrap_or_else(PoisonError::into_inner) = table.clone();
    send(Command::Abbreviations(table));
}

/// A copy of the abbreviation list, for the editor.
pub fn abbreviations() -> Abbreviations {
    ABBREVIATION_LIST.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Record whether the abbreviation editor's key box has the focus.
pub fn set_in_literal_field(on: bool) {
    IN_LITERAL_FIELD.store(on, Ordering::Relaxed);
}

/// Reset the composition session — called on foreground change.
pub fn reset_engine() {
    send(Command::Reset);
}

/// Enable/disable "Quick Vietnamese" on the engine (persists across resets).
pub fn set_quick_vietnamese(on: bool) {
    send(Command::QuickVietnamese(on));
}

/// Enable/disable "Deferred diacritics" (Bỏ dấu sau) on the engine — only
/// effective while Quick Vietnamese is also on (persists across resets).
pub fn set_deferred_diacritics(on: bool) {
    send(Command::DeferredDiacritics(on));
}

// MARK: - The hook thread

/// The running hook thread.
pub struct HookThread {
    id: u32,
    handle: JoinHandle<()>,
}

/// Start the hook thread and wait until its hooks are installed.
pub fn start() -> HookThread {
    let (ready, started) = mpsc::channel();
    let handle = std::thread::spawn(move || unsafe { run(ready) });
    let id = started.recv().expect("hook thread did not start");
    HookThread { id, handle }
}

impl HookThread {
    /// Remove the hooks and wait for the thread to end.
    pub fn stop(self) {
        // Joining is safe: the thread never waits for the window thread.
        if unsafe { PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok() {
            let _ = self.handle.join();
        }
    }
}

/// The hook thread: install the hooks, then pump messages until WM_QUIT.
unsafe fn run(ready: Sender<u32>) {
    let commands = COMMANDS.1.lock().unwrap_or_else(PoisonError::into_inner).take();
    let Some(commands) = commands else { return }; // already started
    STATE.with(|s| *s.borrow_mut() = Some((HookState::new(), commands)));

    // Create the message queue before `stop` can post to it.
    let mut msg = MSG::default();
    let _ = PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_NOREMOVE);

    let mut hooks = Hooks::default();
    hooks.install();
    SetTimer(HWND::default(), 0, HOOK_WATCHDOG_MS, None);
    let _ = ready.send(GetCurrentThreadId());

    while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
        if msg.message == WM_TIMER {
            // Keeps the queue short while there is no input.
            with_state(|_| ());
            hooks.check();
        }
    }
    hooks.remove();
}

/// The installed low-level hooks. They belong to the thread that installs
/// them, so this is only ever used on the hook thread.
#[derive(Default)]
struct Hooks {
    keyboard: HHOOK,
    mouse: HHOOK,
}

impl Hooks {
    unsafe fn remove(&mut self) {
        for hook in [std::mem::take(&mut self.keyboard), std::mem::take(&mut self.mouse)] {
            if !hook.is_invalid() {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
    }

    /// (Re)install both hooks, replacing any previous ones. A failure is left
    /// for the watchdog to retry rather than aborting.
    unsafe fn install(&mut self) {
        self.remove();
        let hinst = GetModuleHandleW(None).map(|m| HINSTANCE(m.0)).unwrap_or_default();
        self.keyboard =
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), hinst, 0).unwrap_or_default();
        self.mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hinst, 0).unwrap_or_default();
    }

    /// Watchdog tick. Windows removes a low-level hook without notice when a
    /// callback overruns LowLevelHooksTimeout (common while the machine is busy
    /// right after sign-in), leaving NovaKey running but typing plain letters.
    /// There is no API to ask whether a hook is alive, so compare the system's
    /// last-input time with the last event our hooks saw: input they missed means
    /// they are gone, so install them again.
    unsafe fn check(&mut self) {
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if !GetLastInputInfo(&mut info).as_bool() {
            return;
        }
        // Wrapping tick arithmetic; a "negative" gap means the hook saw newer input.
        let missed = info.dwTime.wrapping_sub(LAST_HOOK_TIME.load(Ordering::Relaxed));
        let stale = missed > HOOK_STALE_MS && missed < u32::MAX / 2;
        // Let fresh input settle first: the hook may simply not have run yet.
        let settled = GetTickCount().wrapping_sub(info.dwTime) >= HOOK_STALE_MS;
        if self.keyboard.is_invalid() || self.mouse.is_invalid() || (stale && settled) {
            self.install();
            // Count the missed input as seen so an app our hooks cannot observe
            // (an elevated window) does not trigger a reinstall on every tick.
            mark_hook_alive(info.dwTime);
        }
    }
}

// MARK: - Callbacks

/// Low-level keyboard hook callback.
unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 {
        return CallNextHookEx(None, code, wparam, lparam);
    }

    let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    mark_hook_alive(kb.time);

    // Skip our own injected events (equivalent of the macOS source stateID).
    // We intentionally do NOT skip all LLKHF_INJECTED — only our tagged input.
    if kb.dwExtraInfo == NOVAKEY_MAGIC {
        return CallNextHookEx(None, code, wparam, lparam);
    }

    let msg = wparam.0 as u32;
    let vk_code = kb.vk_code_u32();

    // Modifier-only toggle (Ctrl+Shift, …). Fed every key event, including
    // releases, and checked before the enabled/keydown filters below so the
    // shortcut still turns Vietnamese back *on*. The key is never suppressed —
    // modifiers on their own do nothing in the focused app anyway.
    let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    if down || msg == WM_KEYUP || msg == WM_SYSKEYUP {
        if with_state(|s| s.combo.on_key(vk_code, down)) == Some(true) {
            crate::post_toggle();
        }
    }

    if !down {
        return CallNextHookEx(None, code, wparam, lparam);
    }

    // Paused in this app by the per-app rules, or typing into the literal
    // text box -> behave like a plain keyboard.
    if !is_app_allowed() || IN_LITERAL_FIELD.load(Ordering::Relaxed) {
        return CallNextHookEx(None, code, wparam, lparam);
    }

    let key = match vk::classify(vk_code) {
        Some(k) => k,
        None => return CallNextHookEx(None, code, wparam, lparam), // modifier/toggle
    };

    let ctrl = key_down(VK_CONTROL.0) || key_down(VK_LWIN.0) || key_down(VK_RWIN.0);
    let alt = key_down(VK_MENU.0);
    let shift = shift_state_for_letter();
    let vietnamese = is_enabled();

    // Tab after an abbreviation replaces it with its expansion, in either
    // language. The Tab is consumed, so it does not also move the focus or
    // trigger a shell's completion; a Tab that expands nothing passes through.
    if vk_code == VK_TAB.0 as u32 && !ctrl && !alt && !key_down(VK_SHIFT.0) {
        let expansion = may_expand_abbreviation()
            .then(|| with_state(|s| s.expand_abbreviation(vietnamese)).flatten())
            .flatten();
        if let Some(EngineResult::Restore { backspaces, text }) = expansion {
            send_replace(backspaces, &text);
            return LRESULT(1);
        }
    }
    with_state(|s| s.track_word(key, shift, ctrl || alt, vk_code));

    // English: nothing to compose.
    if !vietnamese {
        return CallNextHookEx(None, code, wparam, lparam);
    }

    let result =
        with_state(|s| s.process_key(key, shift, ctrl, alt)).unwrap_or(EngineResult::PassThrough);

    match result {
        EngineResult::PassThrough | EngineResult::WordBreak => {
            CallNextHookEx(None, code, wparam, lparam)
        }
        EngineResult::Replace { backspaces, text } => {
            // KEYEVENTF_UNICODE already emits each code unit as its own event, so
            // the batch is inherently "step by step" at the unit level; the flag
            // is retained for parity with macOS and future tuning.
            let _ = STEP_BY_STEP.load(Ordering::Relaxed);
            send_replace(backspaces, &text);
            LRESULT(1) // suppress the original key
        }
        EngineResult::Restore { backspaces, text } => {
            send_restore(backspaces, &text, vk_code);
            LRESULT(1)
        }
    }
}

/// Send a `Replace`: delete `backspaces` characters and type `text`.
fn send_replace(backspaces: usize, text: &str) {
    let inputs = if backspaces > 0 && should_guard_autocomplete() {
        // U+202F collapses the URL-bar autocomplete selection; +1 BS
        // deletes it back out.
        let mut v = sender::build_autocomplete_prefix();
        v.extend(sender::build_replace(backspaces + 1, text));
        v
    } else {
        sender::build_replace(backspaces, text)
    };
    sender::send(&inputs);
}

/// Send a `Restore`: suppress the original word-break key and re-inject it
/// after the replacement text so ordering is preserved.
fn send_restore(backspaces: usize, text: &str, vk_code: u32) {
    let inputs = if backspaces > 0 && should_guard_autocomplete() {
        let mut v = sender::build_autocomplete_prefix();
        v.extend(sender::build_restore(backspaces + 1, text, vk_code as u16));
        v
    } else {
        sender::build_restore(backspaces, text, vk_code as u16)
    };
    sender::send(&inputs);
}

/// Whether abbreviations are on and allowed where the user is typing.
fn may_expand_abbreviation() -> bool {
    ABBREVIATIONS_ON.load(Ordering::Relaxed) && !IN_OWN_WINDOW.load(Ordering::Relaxed)
}

/// Low-level mouse hook callback — any button/press resets the session so we
/// don't compose across a click that moved the caret.
unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        mark_hook_alive((*(lparam.0 as *const MSLLHOOKSTRUCT)).time);
        // WM_LBUTTONDOWN(0x0201), RBUTTONDOWN(0x0204), MBUTTONDOWN(0x0207)
        let msg = wparam.0 as u32;
        if matches!(msg, 0x0201 | 0x0204 | 0x0207) {
            with_state(HookState::reset);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// Effective case for a letter: Shift XOR CapsLock.
fn shift_state_for_letter() -> bool {
    let shift = key_down(VK_SHIFT.0);
    let caps = unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 0x0001 != 0;
    shift ^ caps
}

/// Whether a virtual key is physically held. Not `GetKeyState`, whose
/// answer depends on which messages the calling thread has processed.
fn key_down(vk: u16) -> bool {
    (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0
}

/// Small helper to read the vkCode field regardless of the field's exact type.
trait VkCode {
    fn vk_code_u32(&self) -> u32;
}
impl VkCode for KBDLLHOOKSTRUCT {
    fn vk_code_u32(&self) -> u32 {
        self.vkCode
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_word(state: &mut HookState, keys: &str) -> String {
        for c in keys.chars() {
            state.track_word(KeyClass::Letter(c), false, false, c.to_ascii_uppercase() as u32);
            state.process_key(KeyClass::Letter(c), false, false, false);
        }
        let ActivePair::InPlace(engine) = &state.pair;
        engine.buffer.text()
    }

    #[test]
    fn queued_reset_applies_before_the_next_key() {
        let (tx, rx) = mpsc::channel();
        let mut state = HookState::new();
        assert_eq!(type_word(&mut state, "a"), "a");
        tx.send(Command::Reset).unwrap();
        state.drain(&rx);
        // Without the reset this second "a" would make "â".
        assert_eq!(type_word(&mut state, "a"), "a");
    }

    #[test]
    fn commands_apply_in_order() {
        let (tx, rx) = mpsc::channel();
        let mut state = HookState::new();
        for on in [true, false, true] {
            tx.send(Command::QuickVietnamese(on)).unwrap();
        }
        tx.send(Command::Reset).unwrap();
        state.drain(&rx);
        assert_eq!(type_word(&mut state, "tw"), "tư");
        for on in [true, false] {
            tx.send(Command::QuickVietnamese(on)).unwrap();
        }
        tx.send(Command::Reset).unwrap();
        state.drain(&rx);
        assert_eq!(type_word(&mut state, "tw"), "tw");
    }

    #[test]
    fn abbreviations_reach_the_hook_state() {
        let (tx, rx) = mpsc::channel();
        let mut state = HookState::new();
        let mut table = Abbreviations::new();
        table.insert("btw", "by the way").unwrap();
        tx.send(Command::Abbreviations(table)).unwrap();
        state.drain(&rx);
        for vietnamese in [true, false] {
            state.reset();
            type_word(&mut state, "btw");
            match state.expand_abbreviation(vietnamese) {
                Some(EngineResult::Restore { backspaces: 3, text }) => {
                    assert_eq!(text, "by the way")
                }
                other => panic!("vietnamese={vietnamese}: {other:?}"),
            }
        }
    }

    #[test]
    fn mod_combo_command_arms_the_shortcut() {
        let (tx, rx) = mpsc::channel();
        let mut state = HookState::new();
        tx.send(Command::ModCombo(0x0002 | 0x0004)).unwrap(); // Ctrl+Shift
        state.drain(&rx);
        state.combo.on_key(0xA2, true);
        state.combo.on_key(0xA0, true);
        assert!(state.combo.on_key(0xA0, false));
    }

    #[test]
    fn state_exists_only_on_the_hook_thread() {
        assert_eq!(with_state(|_| ()), None);
    }

    /// Installs the real hooks for a moment, passing every key through.
    #[test]
    fn hook_thread_starts_and_stops() {
        set_app_allowed(false);
        let thread = start();
        assert_ne!(thread.id, unsafe { GetCurrentThreadId() });
        assert!(!thread.handle.is_finished());
        thread.stop(); // hangs here if WM_QUIT is lost
        // The thread is gone, and its command queue with it.
        assert!(COMMANDS.0.send(Command::Reset).is_err());
        set_app_allowed(true);
    }
}
