//! hook.rs
//! The hook thread: owns the engine, installs the WH_KEYBOARD_LL / WH_MOUSE_LL
//! hooks and runs the message loop their callbacks are delivered to.
//!
//! The callbacks must never block (a >300 ms stall makes Windows silently drop
//! the hook), so they do no I/O or logging, and the only lock they take guards
//! handing a view to the floating box. Having their own thread keeps slow work
//! on the window thread from stalling them too.
//!
//! Other threads never touch the engine. Simple on/off state is in atomics;
//! everything else goes through `COMMANDS`, which the callbacks empty before
//! they look at a key. So a change sent before a keystroke always applies to
//! it, which messages posted to the thread would not guarantee: Windows
//! delivers hook callbacks ahead of posted messages. `send` still wakes the
//! thread, because a command can have work that must not wait for a key, such as
//! closing the floating box.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetLastInputInfo, INPUT, LASTINPUTINFO, VIRTUAL_KEY, VK_BACK,
    VK_CAPITAL, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_LWIN, VK_MENU, VK_RETURN, VK_RIGHT,
    VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, KillTimer, PeekMessageW, PostThreadMessageW, SetTimer, SetWindowsHookExW,
    UnhookWindowsHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_NULL, WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_TIMER,
};

use jpk_compose::{Key, Outcome, View};
use novakey_core::{Abbreviations, EngineResult, KeyClass, TelexEngine, WordTracker};

use crate::hotkey::ComboWatcher;
use crate::pairs::{ActivePair, ComposePair, Learning};
use crate::sender::{self, Button, NOVAKEY_MAGIC};
use crate::{focus, keys, overlay, vk};

/// How often the hook thread checks that its hooks are still installed.
const HOOK_WATCHDOG_MS: u32 = 3_000;
/// Input the hooks haven't seen for this long means Windows dropped them.
const HOOK_STALE_MS: u32 = 1_500;
/// Learned words are saved this long after a pick, so several share one write.
const SAVE_DELAY_MS: u32 = 2_000;

/// A change to the hook thread's state, sent from another thread.
enum Command {
    /// Forget the word or sentence being composed.
    Reset,
    /// Put a sentence being composed into the app.
    Commit,
    /// Switch to this pair.
    Pair(ActivePair),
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

/// The hook thread's id, 0 until it runs.
static THREAD_ID: AtomicU32 = AtomicU32::new(0);

fn send(command: Command) {
    // Fails only once the hook thread has exited, when nothing is left to change.
    let _ = COMMANDS.0.send(command);
    let id = THREAD_ID.load(Ordering::Relaxed);
    if id != 0 {
        unsafe {
            let _ = PostThreadMessageW(id, WM_NULL, WPARAM(0), LPARAM(0));
        }
    }
}

/// What the state wants done once it is no longer borrowed (see `with_state`).
#[derive(Default)]
struct Outbox {
    input: Vec<INPUT>,
    /// The new contents of the floating box; inner `None` closes it.
    view: Option<Option<View>>,
    /// Text went to the app while composing goes on, so its cursor moved.
    moved: bool,
    /// Something was learned: save it soon.
    learned: bool,
    /// The pair that was just replaced.
    retired: Option<Box<ComposePair>>,
}

impl Outbox {
    fn deliver(self) {
        sender::send(&self.input);
        if let Some(view) = self.view {
            overlay::publish(view);
        }
        if self.moved {
            overlay::cursor_moved();
        }
        if self.learned && SAVE_TIMER.get() == 0 {
            SAVE_TIMER.set(unsafe { SetTimer(HWND::default(), 0, SAVE_DELAY_MS, None) });
        }
        if let Some(mut pair) = self.retired {
            // Saving, and freeing 100 MB in small pieces, are too slow for here.
            std::thread::spawn(move || {
                if let Some(learning) = pair.take_unsaved() {
                    learning.write();
                }
            });
        }
    }
}

/// A key press and the modifiers held with it, for the pairs that compose.
#[derive(Clone, Copy, Default)]
struct Press {
    vk: u16,
    scan: u16,
    extended: bool,
    shift: bool,
    ctrl: bool,
    alt: bool,
    win: bool,
    caps: bool,
}

impl Press {
    /// What the key means to the composer, `None` for shortcuts and keys that
    /// don't type (F5, Home, …).
    fn key(&self) -> Option<Key> {
        let vk = VIRTUAL_KEY(self.vk);
        if self.ctrl && !self.alt && !self.win && vk == VK_BACK {
            return Some(Key::CtrlBackspace);
        }
        if self.ctrl || self.alt || self.win {
            return None;
        }
        Some(match vk {
            VK_RETURN => Key::Enter,
            VK_BACK => Key::Backspace,
            VK_ESCAPE => Key::Escape,
            VK_TAB => Key::Tab,
            VK_LEFT => Key::Left,
            VK_RIGHT => Key::Right,
            VK_UP => Key::Up,
            VK_DOWN => Key::Down,
            VK_SPACE if self.shift => Key::ShiftSpace,
            VK_SPACE => Key::Space,
            _ => Key::Char(keys::to_char(self.vk, self.shift, self.caps)?),
        })
    }

    /// The same press, to send again after committed text.
    fn again(&self) -> INPUT {
        sender::key_down(self.vk, self.scan, self.extended)
    }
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
    /// Engine options, kept for the next time English + Vietnamese is chosen.
    quick_vietnamese: bool,
    deferred_diacritics: bool,
    outbox: Outbox,
}

impl HookState {
    fn new() -> HookState {
        HookState {
            pair: ActivePair::InPlace(TelexEngine::new()),
            combo: ComboWatcher::new(),
            abbreviations: Abbreviations::new(),
            word: WordTracker::new(),
            quick_vietnamese: false,
            deferred_diacritics: false,
            outbox: Outbox::default(),
        }
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Reset => self.reset(),
            Command::Commit => {
                self.commit(None);
            }
            Command::Pair(pair) => self.switch_to(pair),
            Command::QuickVietnamese(on) => {
                self.quick_vietnamese = on;
                self.apply_options();
            }
            Command::DeferredDiacritics(on) => {
                self.deferred_diacritics = on;
                self.apply_options();
            }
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

    fn apply_options(&mut self) {
        if let ActivePair::InPlace(engine) = &mut self.pair {
            engine.set_quick_vietnamese(self.quick_vietnamese);
            engine.set_deferred_diacritics(self.deferred_diacritics);
        }
    }

    fn switch_to(&mut self, pair: ActivePair) {
        self.commit(None);
        self.word.boundary();
        if let ActivePair::Compose(old) = std::mem::replace(&mut self.pair, pair) {
            self.outbox.retired = Some(old);
        }
        self.apply_options();
    }

    fn reset(&mut self) {
        match &mut self.pair {
            ActivePair::InPlace(engine) => engine.reset_session(),
            ActivePair::Compose(pair) => {
                if pair.composer.cancel() {
                    self.outbox.view = Some(None);
                }
            }
        }
        self.word.boundary();
    }

    /// Put the sentence being composed into the app, followed by `then` (the key
    /// or click that ended it). Returns false, doing nothing, if there is none.
    fn commit(&mut self, then: Option<INPUT>) -> bool {
        let ActivePair::Compose(pair) = &mut self.pair else { return false };
        let Some(text) = pair.composer.take_commit() else { return false };
        self.outbox.input.extend(sender::build_replace(0, &text));
        self.outbox.input.extend(then);
        self.outbox.view = Some(None);
        true
    }

    /// Handle a key press with a pair that composes; true means the app must not
    /// get it. `None` if the active pair works in place.
    fn compose_key(&mut self, press: Press, on: bool, password: bool) -> Option<bool> {
        let ActivePair::Compose(pair) = &mut self.pair else { return None };
        if !on || keys::is_plain_modifier(press.vk) {
            return Some(false);
        }
        if password {
            // The focus got here mid-sentence: that text was for another field.
            self.reset();
            return Some(false);
        }
        let Some(key) = press.key() else {
            // Ctrl+S must save what was typed, so the text goes first.
            return Some(self.commit(Some(press.again())));
        };
        let swallow = match pair.composer.key(&mut pair.engine, key) {
            Outcome::PassThrough => false,
            Outcome::Handled => true,
            Outcome::Commit { text, resend } => {
                self.outbox.moved = pair.composer.is_composing();
                self.outbox.input.extend(sender::build_replace(0, &text));
                self.outbox.input.extend(resend.then(|| press.again()));
                true
            }
        };
        if swallow {
            self.outbox.view = Some(pair.composer.view());
        }
        self.outbox.learned |= pair.note_learned();
        Some(swallow)
    }

    /// Handle a mouse button going down; true means the app must not get it. A
    /// click moves the caret, so composing ends: in place by forgetting the
    /// word, in the floating box by sending the text ahead of the click.
    fn click(&mut self, button: Button) -> bool {
        if self.commit(Some(sender::mouse_down(button))) {
            return true;
        }
        self.reset();
        false
    }

    fn take_unsaved(&mut self) -> Option<Learning> {
        match &mut self.pair {
            ActivePair::InPlace(_) => None,
            ActivePair::Compose(pair) => pair.take_unsaved(),
        }
    }

    fn process_key(&mut self, key: KeyClass, shift: bool, ctrl: bool, alt: bool) -> EngineResult {
        match &mut self.pair {
            ActivePair::InPlace(engine) => engine.process_key(key, shift, ctrl, alt),
            ActivePair::Compose(_) => EngineResult::PassThrough,
        }
    }

    /// The replacement for the word Tab is ending, if it is an abbreviation
    /// that started at a clean boundary. In Vietnamese the engine knows both
    /// what is on screen and the keys behind it; in English the tracker's
    /// letters are what is on screen.
    fn expand_abbreviation(&mut self, vietnamese: bool) -> Option<EngineResult> {
        if !self.word.is_clean() {
            return None;
        }
        let ActivePair::InPlace(engine) = &mut self.pair else { return None };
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
    /// The running timer that will save learned words, 0 if none.
    static SAVE_TIMER: Cell<usize> = const { Cell::new(0) };
}

/// Run `f` on the hook state, with pending commands applied first. `None` off
/// the hook thread. `f` must not send input or call the next hook: either could
/// re-enter a callback while the state is borrowed. It fills the outbox instead,
/// which is delivered here once the state is free.
fn with_state<R>(f: impl FnOnce(&mut HookState) -> R) -> Option<R> {
    let (result, outbox) = STATE.with(|s| {
        s.borrow_mut().as_mut().map(|(state, commands)| {
            state.drain(commands);
            (f(state), std::mem::take(&mut state.outbox))
        })
    })?;
    outbox.deliver();
    Some(result)
}

/// The user's abbreviation list, for the editor and Settings. The hook thread
/// works on its own copy and never takes this lock.
static ABBREVIATION_LIST: LazyLock<Mutex<Abbreviations>> =
    LazyLock::new(|| Mutex::new(Abbreviations::new()));

/// Arm the modifier-only toggle shortcut (0 disables it).
pub fn set_mod_combo(mods: u32) {
    send(Command::ModCombo(mods));
}

/// Whether the active pair is on (toggled from the tray/hotkey).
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

/// Switch to another pair. The one it replaces is freed.
pub fn set_pair(pair: ActivePair) {
    send(Command::Pair(pair));
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    if !on {
        // Don't strand a half-typed sentence.
        send(Command::Commit);
    }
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
    THREAD_ID.store(GetCurrentThreadId(), Ordering::Relaxed);
    let _ = ready.send(GetCurrentThreadId());

    while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
        // Apply what `send` woke us for.
        with_state(|_| ());
        if msg.message == WM_TIMER {
            if msg.wParam.0 == SAVE_TIMER.get() {
                let _ = KillTimer(HWND::default(), SAVE_TIMER.take());
                if let Some(learning) = with_state(HookState::take_unsaved).flatten() {
                    std::thread::spawn(|| learning.write());
                }
            } else {
                hooks.check();
            }
        }
    }
    hooks.remove();
    THREAD_ID.store(0, Ordering::Relaxed);
    // Quitting for an update can happen mid-sentence.
    with_state(|s| s.commit(None));
    if let Some(learning) = with_state(HookState::take_unsaved).flatten() {
        learning.write();
    }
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

    // Pairs that compose handle the key here; English + Vietnamese goes on below.
    let press = Press {
        vk: vk_code as u16,
        scan: kb.scanCode as u16,
        extended: (kb.flags & LLKHF_EXTENDED).0 != 0,
        shift: key_down(VK_SHIFT.0),
        ctrl: key_down(VK_CONTROL.0),
        alt: key_down(VK_MENU.0),
        // The Win key itself counts: Start opens, so the text goes first.
        win: key_down(VK_LWIN.0)
            || key_down(VK_RWIN.0)
            || [VK_LWIN.0, VK_RWIN.0].contains(&(vk_code as u16)),
        caps: caps_lock(),
    };
    let composed =
        with_state(|s| s.compose_key(press, is_enabled(), focus::in_password_field())).flatten();
    if let Some(swallow) = composed {
        return if swallow { LRESULT(1) } else { CallNextHookEx(None, code, wparam, lparam) };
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

/// Low-level mouse hook callback: a button press ends what is being composed.
unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let mouse = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        mark_hook_alive(mouse.time);
        let button = match wparam.0 as u32 {
            WM_LBUTTONDOWN => Some(Button::Left),
            WM_RBUTTONDOWN => Some(Button::Right),
            WM_MBUTTONDOWN => Some(Button::Middle),
            _ => None,
        };
        // Not for the click we send again after committed text.
        let button = button.filter(|_| mouse.dwExtraInfo != NOVAKEY_MAGIC);
        if button.is_some_and(|b| with_state(|s| s.click(b)) == Some(true)) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// Effective case for a letter: Shift XOR CapsLock.
fn shift_state_for_letter() -> bool {
    key_down(VK_SHIFT.0) ^ caps_lock()
}

fn caps_lock() -> bool {
    unsafe { GetKeyState(VK_CAPITAL.0 as i32) & 0x0001 != 0 }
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
    use crate::pairs::{tests::TempAppData, PairId};
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT_KEYBOARD, INPUT_MOUSE, KEYEVENTF_KEYUP};

    fn type_word(state: &mut HookState, keys: &str) -> String {
        for c in keys.chars() {
            state.track_word(KeyClass::Letter(c), false, false, c.to_ascii_uppercase() as u32);
            state.process_key(KeyClass::Letter(c), false, false, false);
        }
        let ActivePair::InPlace(engine) = &state.pair else { panic!("not in place") };
        engine.buffer.text()
    }

    /// A state with English + Japanese active, or `None` if the packs aren't built.
    fn japanese(name: &str) -> Option<HookState> {
        let data = TempAppData::new(name);
        if !data.install_packs() {
            return None;
        }
        let mut state = HookState::new();
        state.apply(Command::QuickVietnamese(true));
        state.apply(Command::Pair(ActivePair::Compose(Box::new(data.load(PairId::EnJa).unwrap()))));
        Some(state)
    }

    fn press(vk: u16) -> Press {
        Press { vk, ..Press::default() }
    }

    /// Press letter keys; every one must be swallowed.
    fn compose(state: &mut HookState, letters: &str) {
        for c in letters.chars() {
            let key = press(c.to_ascii_uppercase() as u16);
            assert_eq!(state.compose_key(key, true, false), Some(true));
        }
    }

    /// Take the outbox: the text sent, the keys after it, and whether the box
    /// was closed.
    fn delivered(state: &mut HookState) -> (String, Vec<u16>, bool) {
        let out = std::mem::take(&mut state.outbox);
        let (mut units, mut resent) = (Vec::new(), Vec::new());
        for input in &out.input {
            assert_eq!(input.r#type, INPUT_KEYBOARD);
            let ki = unsafe { input.Anonymous.ki };
            assert_eq!(ki.dwExtraInfo, NOVAKEY_MAGIC);
            if ki.wVk.0 != 0 {
                resent.push(ki.wVk.0);
            } else if (ki.dwFlags & KEYEVENTF_KEYUP).0 == 0 {
                assert!(resent.is_empty(), "text after the key that ended it");
                units.push(ki.wScan);
            }
        }
        (String::from_utf16(&units).unwrap(), resent, matches!(out.view, Some(None)))
    }

    #[test]
    fn japanese_goes_to_the_box_then_the_app() {
        let Some(mut state) = japanese("enter") else { return };
        compose(&mut state, "ashita");
        assert!(matches!(&state.outbox.view, Some(Some(v)) if v.typed == "ashita"));
        assert_eq!(delivered(&mut state), (String::new(), vec![], false));
        assert_eq!(state.compose_key(press(VK_RETURN.0), true, false), Some(true));
        assert_eq!(delivered(&mut state), ("明日".into(), vec![VK_RETURN.0], true));
        // Nothing composed: Enter is the app's.
        assert_eq!(state.compose_key(press(VK_RETURN.0), true, false), Some(false));
    }

    #[test]
    fn a_shortcut_or_click_sends_the_text_first() {
        let Some(mut state) = japanese("shortcut") else { return };
        let ctrl_s = Press { ctrl: true, ..press(b'S' as u16) };
        assert_eq!(state.compose_key(ctrl_s, true, false), Some(false));
        compose(&mut state, "ashita");
        assert_eq!(state.compose_key(press(VK_SHIFT.0), true, false), Some(false));
        assert_eq!(state.compose_key(ctrl_s, true, false), Some(true));
        assert_eq!(delivered(&mut state), ("明日".into(), vec![b'S' as u16], true));

        // Alt+Tab: the text goes before Alt, not while it is held.
        compose(&mut state, "ashita");
        assert_eq!(state.compose_key(Press { alt: true, ..press(0xA4) }, true, false), Some(true));
        assert_eq!(delivered(&mut state), ("明日".into(), vec![0xA4], true));

        assert!(!state.click(Button::Left));
        compose(&mut state, "ashita");
        assert!(state.click(Button::Left));
        assert_eq!(state.outbox.input.last().unwrap().r#type, INPUT_MOUSE);
    }

    #[test]
    fn turning_off_or_switching_sends_the_text_and_focus_change_drops_it() {
        let Some(mut state) = japanese("ending") else { return };
        compose(&mut state, "ashita");
        state.apply(Command::Reset);
        assert_eq!(delivered(&mut state), (String::new(), vec![], true));

        compose(&mut state, "ashita");
        state.apply(Command::Commit);
        state.apply(Command::Reset); // as `set_enabled(false)` does
        assert_eq!(delivered(&mut state), ("明日".into(), vec![], true));
        assert_eq!(state.compose_key(press(b'A' as u16), false, false), Some(false));

        compose(&mut state, "ashita");
        state.apply(Command::Pair(ActivePair::InPlace(TelexEngine::new())));
        assert!(state.outbox.retired.is_some());
        assert_eq!(delivered(&mut state), ("明日".into(), vec![], true));
        assert_eq!(state.compose_key(press(b'A' as u16), true, false), None);
        // The options set while another pair was active still count.
        assert_eq!(type_word(&mut state, "tw"), "tư");
    }

    #[test]
    fn password_fields_get_plain_keys() {
        let Some(mut state) = japanese("password") else { return };
        compose(&mut state, "linh");
        assert_eq!(state.compose_key(press(b'S' as u16), true, true), Some(false));
        assert_eq!(delivered(&mut state), (String::new(), vec![], true));
    }

    #[test]
    fn a_pick_is_kept_for_saving() {
        let Some(mut state) = japanese("pick") else { return };
        compose(&mut state, "kinou");
        assert!(state.take_unsaved().is_none());
        for vk in [VK_TAB, VK_RETURN] {
            state.compose_key(press(vk.0), true, false);
        }
        assert!(state.outbox.learned);
        assert!(state.take_unsaved().is_some());
        assert!(state.take_unsaved().is_none());
    }

    /// Bytes of memory only this process uses.
    fn private_bytes() -> usize {
        let mut info = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = std::mem::size_of_val(&info) as u32;
        unsafe {
            GetProcessMemoryInfo(GetCurrentProcess(), &mut info as *mut _ as *mut _, size).unwrap();
        }
        info.PrivateUsage
    }

    #[test]
    #[ignore = "measures memory; run alone with --ignored --nocapture --release"]
    fn switching_pairs_does_not_grow_memory() {
        let data = TempAppData::new("memory");
        assert!(data.install_packs());
        let mut state = HookState::new();
        let mut switch = |pair: PairId| {
            let next = match pair {
                PairId::EnVi => ActivePair::InPlace(TelexEngine::new()),
                _ => ActivePair::Compose(Box::new(data.load(pair).unwrap())),
            };
            state.apply(Command::Pair(next));
            state.outbox = Outbox::default();
            private_bytes() / 1024
        };
        println!("start: {} KB", private_bytes() / 1024);
        let mut rounds = Vec::new();
        for _ in 0..7 {
            rounds.push([PairId::EnJa, PairId::ViJa, PairId::EnVi].map(&mut switch));
            println!("EN+JA, VI+JA, EN+VN: {:?} KB", rounds.last().unwrap());
        }
        for i in 0..3 {
            assert!(rounds[6][i] < rounds[1][i] + 5 * 1024, "grew: {rounds:?}");
        }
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
