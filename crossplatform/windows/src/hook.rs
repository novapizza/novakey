//! hook.rs
//! The hook thread: owns the engine, installs the WH_KEYBOARD_LL / WH_MOUSE_LL
//! hooks and runs the message loop their callbacks are delivered to.
//!
//! The callbacks must never block (a >300 ms stall makes Windows silently drop
//! the hook), so they do no I/O or logging, and the only lock they take guards
//! handing the choice list to its popup. Having their own thread keeps slow work
//! on the window thread from stalling them too.
//!
//! Other threads never touch the engine. Simple on/off state is in atomics;
//! everything else goes through `COMMANDS`, which the callbacks empty before
//! they look at a key. So a change sent before a keystroke always applies to
//! it, which messages posted to the thread would not guarantee: Windows
//! delivers hook callbacks ahead of posted messages. `send` still wakes the
//! thread, because a command can have work that must not wait for a key, such as
//! closing the choice list.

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
    GetAsyncKeyState, GetKeyState, GetLastInputInfo, LASTINPUTINFO, VIRTUAL_KEY, VK_BACK,
    VK_CAPITAL, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_LWIN, VK_MENU, VK_RETURN, VK_RIGHT,
    VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, KillTimer, PeekMessageW, PostThreadMessageW, SetTimer, SetWindowsHookExW,
    UnhookWindowsHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_NULL, WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_TIMER,
};

use jpk_compose::{Key, List, Outcome};
use jpkcore::viet::TelexOptions;
use novakey_core::{Abbreviations, EngineResult, KeyClass, TelexEngine, WordTracker};

use crate::hotkey::ComboWatcher;
use crate::pairs::{ActivePair, ComposePair, Learning};
use crate::sender::{self, NOVAKEY_MAGIC};
use crate::{focus, keys, overlay, vk};

/// How often the hook thread checks that its hooks are still installed.
const HOOK_WATCHDOG_MS: u32 = 3_000;
/// Input the hooks haven't seen for this long means Windows dropped them.
const HOOK_STALE_MS: u32 = 1_500;
/// Learned words are saved this long after a pick, so several share one write.
const SAVE_DELAY_MS: u32 = 2_000;

/// How long an app gets to move the focus after a key or click that can do so.
/// Asked earlier, the password check could answer for the field before.
const FOCUS_SETTLE_MS: u32 = 250;

/// A change to the hook thread's state, sent from another thread.
enum Command {
    /// Forget the word or sentence being composed. It stays in the app.
    Reset,
    /// The text cursor was in no password field when this composition (see
    /// `HookState::composition`) started.
    NoPassword(u32),
    /// The focus went to another field at this time (GetTickCount clock).
    FocusMoved(u32),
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
    /// Delete this many characters, then type this text.
    edit: Option<(usize, String)>,
    /// The choice list to show; inner `None` closes it.
    list: Option<Option<List>>,
    /// This composition started: ask whether it is in a password field, after
    /// this many milliseconds.
    check: Option<(u32, u32)>,
    /// Something was learned: save it soon.
    learned: bool,
    /// The pair that was just replaced.
    retired: Option<Box<ComposePair>>,
}

impl Outbox {
    fn deliver(self) {
        if let Some((backspaces, text)) = self.edit {
            send_replace(backspaces, &text);
        }
        if let Some(list) = self.list {
            overlay::publish(list);
        }
        if let Some((composition, wait)) = self.check {
            overlay::check_password(composition, wait);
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
    shift: bool,
    ctrl: bool,
    alt: bool,
    win: bool,
    caps: bool,
    /// When, on the GetTickCount clock.
    time: u32,
}

impl Press {
    /// What the key means to the composer, `None` for shortcuts and keys that
    /// don't type (F5, Home, …).
    fn key(&self) -> Option<Key> {
        let vk = VIRTUAL_KEY(self.vk);
        if self.ctrl || self.alt || self.win {
            return None;
        }
        Some(match vk {
            VK_RETURN => Key::Enter,
            VK_BACK => Key::Backspace,
            VK_ESCAPE => Key::Escape,
            VK_TAB if self.shift => return None,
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
    /// Telex options, kept for the next time a pair with Vietnamese is chosen.
    quick_vietnamese: bool,
    deferred_diacritics: bool,
    /// Counts what the pairs that compose started, to tell a late answer about
    /// an earlier one apart.
    composition: u32,
    /// When it started.
    started: u32,
    /// The last key or click that can move the focus.
    may_move: Option<u32>,
    /// The answer for it came: no password field, so letters may be converted.
    allowed: bool,
    /// The choice list is open.
    list_open: bool,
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
            composition: 0,
            started: 0,
            may_move: None,
            allowed: false,
            list_open: false,
            outbox: Outbox::default(),
        }
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Reset => self.reset(),
            Command::NoPassword(composition) => self.allowed |= composition == self.composition,
            Command::FocusMoved(time) => {
                // Typing that began after the move is already in the new field.
                let before = time.wrapping_sub(self.started) < u32::MAX / 2;
                if before && matches!(&self.pair, ActivePair::Compose(p) if p.is_composing()) {
                    self.reset();
                }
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
        match &mut self.pair {
            ActivePair::InPlace(engine) => {
                engine.set_quick_vietnamese(self.quick_vietnamese);
                engine.set_deferred_diacritics(self.deferred_diacritics);
            }
            ActivePair::Compose(pair) => {
                pair.set_telex(TelexOptions {
                    quick: self.quick_vietnamese,
                    deferred: self.quick_vietnamese && self.deferred_diacritics,
                });
                // What is on the screen was read with the old options.
                self.reset();
            }
        }
    }

    fn switch_to(&mut self, pair: ActivePair) {
        self.reset();
        if let ActivePair::Compose(old) = std::mem::replace(&mut self.pair, pair) {
            self.outbox.retired = Some(old);
        }
        self.apply_options();
    }

    fn reset(&mut self) {
        match &mut self.pair {
            ActivePair::InPlace(engine) => engine.reset_session(),
            ActivePair::Compose(pair) => {
                pair.end();
                // An answer still on its way is about the text before.
                self.composition = self.composition.wrapping_add(1);
                self.allowed = false;
                if std::mem::take(&mut self.list_open) {
                    self.outbox.list = Some(None);
                }
            }
        }
        self.word.boundary();
    }

    /// Convert the letters typed while we didn't know whether they were a
    /// password. Not from a key callback: the key would arrive before the edit.
    fn convert_waiting(&mut self) {
        if !std::mem::take(&mut self.allowed) {
            return;
        }
        if let ActivePair::Compose(pair) = &mut self.pair {
            if let Outcome::Edit { backspaces, text } = pair.release() {
                self.outbox.edit = Some((backspaces, text));
            }
        }
    }

    /// Handle a key press with a pair that composes; true means the app must not
    /// get it. `None` if the active pair works in place.
    fn compose_key(&mut self, press: Press, on: bool, password: bool) -> Option<bool> {
        let ActivePair::Compose(pair) = &mut self.pair else { return None };
        if !on || keys::is_plain_modifier(press.vk) {
            return Some(false);
        }
        if password {
            self.may_move = Some(press.time);
            self.reset();
            return Some(false);
        }
        let Some(key) = press.key() else {
            // A shortcut, or a key that may move the cursor: the text is done.
            self.may_move = Some(press.time);
            self.reset();
            return Some(false);
        };
        let starting = !pair.is_composing();
        if starting {
            pair.hold();
            self.allowed = false;
        } else if std::mem::take(&mut self.allowed) {
            pair.allow();
        }
        let outcome = pair.key(key);
        if starting && pair.is_composing() {
            self.composition = self.composition.wrapping_add(1);
            self.started = press.time;
            let since = self.may_move.map_or(u32::MAX, |t| press.time.wrapping_sub(t));
            self.outbox.check = Some((self.composition, FOCUS_SETTLE_MS.saturating_sub(since)));
        }
        if outcome == Outcome::PassThrough && matches!(key, Key::Tab | Key::Enter | Key::Escape) {
            self.may_move = Some(press.time);
        }
        let list = pair.list();
        if list.is_some() || self.list_open {
            self.list_open = list.is_some();
            self.outbox.list = Some(list.cloned());
        }
        self.outbox.learned |= pair.note_learned();
        Some(match outcome {
            Outcome::PassThrough => false,
            Outcome::Handled => true,
            Outcome::Edit { backspaces, text } => {
                self.outbox.edit = Some((backspaces, text));
                true
            }
        })
    }

    /// A click moves the caret, so the next letter starts afresh.
    fn click(&mut self, time: u32) {
        self.may_move = Some(time);
        self.reset();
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

/// The answer to `overlay::check_password`: an ordinary field.
pub fn no_password(composition: u32) {
    send(Command::NoPassword(composition));
}

/// The focus went to another field, at `time` on the GetTickCount clock.
pub fn focus_moved(time: u32) {
    send(Command::FocusMoved(time));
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
        with_state(HookState::convert_waiting);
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
        shift: key_down(VK_SHIFT.0),
        ctrl: key_down(VK_CONTROL.0),
        alt: key_down(VK_MENU.0),
        // The Win key itself counts: Start opens, so the text is done.
        win: key_down(VK_LWIN.0)
            || key_down(VK_RWIN.0)
            || [VK_LWIN.0, VK_RWIN.0].contains(&(vk_code as u16)),
        caps: caps_lock(),
        // Not `kb.time`, which a program that types for the user can make up.
        time: GetTickCount(),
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
        if matches!(wparam.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
            let now = GetTickCount();
            with_state(|s| s.click(now));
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

    #[test]
    fn korean_goes_straight_into_the_app() {
        let data = TempAppData::new("hook-korean");
        if !data.install_packs() {
            return;
        }
        let mut state = HookState::new();
        state.apply(Command::QuickVietnamese(true));
        state.apply(Command::Pair(ActivePair::Compose(Box::new(data.load(PairId::EnKo).unwrap()))));
        let mut app = String::new();
        compose(&mut state, &mut app, "meetingdptj");
        assert_eq!(app, "meeting에서");
        assert!(hit(&mut state, press(VK_BACK.0)), "a letter, not the whole syllable");
        apply_edit(&mut state, &mut app);
        assert_eq!(app, "meeting엣", "ㅅ joins 에 until a vowel follows");
        assert!(!hit(&mut state, press(VK_TAB.0)) && state.outbox.list.is_none(), "Tab is the app's");
        assert!(!composing(&state));

        // Windows' own Korean keyboard is on, so no answer comes: keys pass.
        for c in "dkssud".chars() {
            assert!(!hit(&mut state, press(c.to_ascii_uppercase() as u16)));
        }
        assert!(state.outbox.edit.is_none());
        // Its Hangul key ends that, and the next word is checked again.
        state.outbox.check = None;
        assert!(!hit(&mut state, press(0x15)));
        app.clear();
        compose(&mut state, &mut app, "dkssud");
        assert_eq!(app, "안녕");
    }

    fn press(vk: u16) -> Press {
        Press { vk, ..Press::default() }
    }

    /// Press a key; returns whether the app must not get it.
    fn hit(state: &mut HookState, press: Press) -> bool {
        state.compose_key(press, true, false).unwrap()
    }

    /// Do what the outbox says to the text in the app.
    fn apply_edit(state: &mut HookState, app: &mut String) {
        if let Some((backspaces, text)) = state.outbox.edit.take() {
            (0..backspaces).for_each(|_| assert!(app.pop().is_some()));
            *app += &text;
        }
    }

    /// Type lowercase letters into the app, each reaching it as it is or as a
    /// correction. The password check is answered at once.
    fn compose(state: &mut HookState, app: &mut String, letters: &str) {
        for c in letters.chars() {
            if !hit(state, press(c.to_ascii_uppercase() as u16)) {
                assert!(state.outbox.edit.is_none(), "the key would arrive first");
                app.push(c);
            }
            apply_edit(state, app);
            if let Some((composition, _)) = state.outbox.check.take() {
                state.apply(Command::NoPassword(composition));
                state.convert_waiting();
                apply_edit(state, app);
            }
        }
    }

    fn composing(state: &HookState) -> bool {
        matches!(&state.pair, ActivePair::Compose(pair) if pair.is_composing())
    }

    #[test]
    fn japanese_goes_straight_into_the_app() {
        let Some(mut state) = japanese("enter") else { return };
        let mut app = String::new();
        compose(&mut state, &mut app, "ashita");
        assert_eq!(app, "明日");
        assert!(state.outbox.list.is_none(), "no popup while typing");
        assert!(!hit(&mut state, press(VK_RETURN.0)), "Enter is the app's");
        assert!(!composing(&state) && state.outbox.edit.is_none());
    }

    #[test]
    fn shortcuts_clicks_and_switches_leave_the_text() {
        let Some(mut state) = japanese("ending") else { return };
        let ends: [fn(&mut HookState); 6] = [
            |s| assert!(!hit(s, Press { ctrl: true, ..press(b'S' as u16) })),
            |s| assert!(!hit(s, Press { alt: true, ..press(0xA4) })),
            |s| assert!(!hit(s, Press { shift: true, ..press(VK_TAB.0) })),
            |s| assert!(!hit(s, press(0x24))), // Home
            |s| s.reset(),                     // a click
            |s| s.apply(Command::Reset),       // focus change, or turned off
        ];
        for end in ends {
            let mut app = String::new();
            compose(&mut state, &mut app, "ashita");
            assert!(!hit(&mut state, press(VK_SHIFT.0)) && composing(&state));
            end(&mut state);
            assert!(!composing(&state) && state.outbox.edit.is_none());
        }
        assert_eq!(state.compose_key(press(b'A' as u16), false, false), Some(false));

        compose(&mut state, &mut String::new(), "ashita");
        state.apply(Command::Pair(ActivePair::InPlace(TelexEngine::new())));
        assert!(state.outbox.retired.is_some() && state.outbox.edit.is_none());
        assert_eq!(state.compose_key(press(b'A' as u16), true, false), None);
        // The options set while another pair was active still count.
        assert_eq!(type_word(&mut state, "tw"), "tư");
    }

    #[test]
    fn password_fields_get_plain_keys() {
        let Some(mut state) = japanese("password") else { return };
        compose(&mut state, &mut String::new(), "linh");
        assert_eq!(state.compose_key(press(b'S' as u16), true, true), Some(false));
        assert!(!composing(&state) && state.outbox.edit.is_none());
    }

    /// Until the check says it is no password, every letter goes in as typed.
    #[test]
    fn nothing_is_converted_before_the_password_check() {
        let Some(mut state) = japanese("check") else { return };
        let ashita = |state: &mut HookState| {
            for c in "ASHITA".bytes() {
                assert!(!hit(state, press(c as u16)));
            }
            assert!(!hit(state, press(VK_TAB.0)) && state.outbox.list.is_none());
            state.outbox.check.take().unwrap().0
        };
        let first = ashita(&mut state);
        state.reset();
        // A late answer about the field before says nothing about this one.
        let second = ashita(&mut state);
        assert_ne!(first, second);
        for c in "ASHIT".bytes() {
            assert!(!hit(&mut state, press(c as u16)));
        }
        let (third, _) = state.outbox.check.take().unwrap();
        for late in [first, second] {
            state.apply(Command::NoPassword(late));
            state.convert_waiting();
            assert!(state.outbox.edit.is_none());
        }
        // Answered between two keys: the next one brings the whole correction,
        // which must not be sent while the key itself is on its way to the app.
        state.apply(Command::NoPassword(third));
        assert!(hit(&mut state, press(b'A' as u16)));
        assert_eq!(state.outbox.edit, Some((5, "明日".into())));
    }

    #[test]
    fn a_focus_move_ends_only_what_was_typed_before_it() {
        let Some(mut state) = japanese("move") else { return };
        let mut app = String::new();
        compose(&mut state, &mut app, "ashita"); // starts at 0
        state.started = 100;
        state.apply(Command::FocusMoved(90)); // the event came late
        assert!(composing(&state));
        state.apply(Command::FocusMoved(110));
        assert!(!composing(&state) && state.outbox.edit.is_none());
        // The clock wraps after 49 days.
        compose(&mut state, &mut app, "ashita");
        state.started = u32::MAX - 5;
        state.apply(Command::FocusMoved(5));
        assert!(!composing(&state));
    }

    /// Right after a key or click that can move the focus, the check waits.
    #[test]
    fn the_password_check_waits_for_the_focus() {
        let Some(mut state) = japanese("settle") else { return };
        let at = |vk, time| Press { time, ..press(vk) };
        let wait = |state: &mut HookState, time| {
            assert!(!hit(state, at(b'A' as u16, time)));
            state.outbox.check.take().unwrap().1
        };
        assert_eq!(wait(&mut state, 1000), 0);
        assert!(!hit(&mut state, at(VK_TAB.0, 1010)));
        assert_eq!(wait(&mut state, 1030), FOCUS_SETTLE_MS - 20);
        assert!(!hit(&mut state, Press { ctrl: true, ..at(b'L' as u16, 2000) }));
        assert_eq!(wait(&mut state, 2100), FOCUS_SETTLE_MS - 100);
        state.click(3000);
        assert_eq!(wait(&mut state, 3000), FOCUS_SETTLE_MS);
        state.reset();
        assert_eq!(wait(&mut state, 5000), 0);
    }

    #[test]
    fn tab_opens_the_list_and_reset_closes_it() {
        let Some(mut state) = japanese("list") else { return };
        compose(&mut state, &mut String::new(), "kinou");
        assert!(hit(&mut state, press(VK_TAB.0)));
        assert!(matches!(&state.outbox.list, Some(Some(list)) if list.items.len() > 1));
        state.reset();
        assert_eq!(state.outbox.list, Some(None));
    }

    #[test]
    fn a_pick_is_kept_for_saving() {
        let Some(mut state) = japanese("pick") else { return };
        compose(&mut state, &mut String::new(), "kinou");
        assert!(state.take_unsaved().is_none());
        for vk in [VK_TAB, VK_TAB, VK_RETURN] {
            state.compose_key(press(vk.0), true, false);
        }
        assert!(state.outbox.learned);
        assert!(state.take_unsaved().is_some());
        assert!(state.take_unsaved().is_none());
    }

    #[test]
    fn telex_options_reach_vietnamese_japanese() {
        let data = TempAppData::new("options");
        if !data.install_packs() {
            return;
        }
        let mut state = HookState::new();
        state.apply(Command::QuickVietnamese(true));
        state.apply(Command::DeferredDiacritics(true));
        state.apply(Command::Pair(ActivePair::Compose(Box::new(data.load(PairId::ViJa).unwrap()))));
        let typed = |state: &mut HookState, keys: &str| {
            state.reset();
            let mut app = String::new();
            compose(state, &mut app, keys);
            app
        };
        assert_eq!(typed(&mut state, "did"), "đi");
        assert_eq!(typed(&mut state, "tw"), "tư");
        assert_eq!(typed(&mut state, "too"), "tô");
        assert_eq!(typed(&mut state, "tooo"), "too");
        assert_eq!(typed(&mut state, "konichiwa"), "こんにちは");
        state.apply(Command::DeferredDiacritics(false));
        assert_eq!(typed(&mut state, "did"), "did");
        assert_eq!(typed(&mut state, "tw"), "tư");
        state.apply(Command::QuickVietnamese(false));
        assert_eq!(typed(&mut state, "tw"), "tw");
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
