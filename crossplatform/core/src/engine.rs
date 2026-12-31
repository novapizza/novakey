//! engine.rs
//! Core Telex input processing engine — port of TelexEngine.swift.
//! Pure logic, no OS dependencies — fully testable.

use crate::abbrev::Abbreviations;
use crate::buffer::SyllableBuffer;
use crate::data::{telex_tone_key, ToneMark, ViChar, VowelModifier, TELEX_VOWEL_MODIFIERS};
use crate::spelling::is_valid_syllable;
use crate::tone::find_tone_position;

// MARK: - Key Classification

/// A platform-neutral classification of an incoming key.
/// The Windows `vk.rs` (and any other frontend) maps raw key events into this
/// before the engine sees them, so the engine stays OS-agnostic.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyClass {
    /// A letter A-Z, carried as its lowercase ASCII form. Case comes from `shift`.
    Letter(char),
    /// The Backspace/Delete key.
    Backspace,
    /// A key that ends the current syllable (space, return, punctuation, arrows…).
    WordBreak,
    /// Any other key the engine doesn't compose with.
    Other,
}

// MARK: - Engine Result

/// The result of processing a single keystroke through the engine.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum EngineResult {
    /// Let the original key event pass through unchanged.
    PassThrough,
    /// Suppress the original key and send `backspaces` backspaces then `text`.
    Replace { backspaces: usize, text: String },
    /// The key is a word break — reset the session and let it through.
    WordBreak,
    /// Emit a replacement (backspace + raw text) THEN let the original key pass.
    /// Used when the accumulated syllable is invalid at word-break time.
    Restore { backspaces: usize, text: String },
}

// MARK: - Telex Engine

/// Processes keystrokes according to the Telex input method.
pub struct TelexEngine {
    /// The current syllable being composed.
    pub buffer: SyllableBuffer,
    /// Whether Vietnamese mode is active.
    pub is_vietnamese_mode: bool,
    /// "Quick Vietnamese" (Windows-only): a lone `w` typed right after a valid
    /// syllable-initial consonant (cluster) becomes `ư`, e.g. "tw" -> "tư",
    /// "chw" -> "chư". Off by default; opted in from Settings.
    pub quick_vietnamese: bool,
    /// "Deferred diacritics" (Vietnamese: "Bỏ dấu sau", Windows-only): a
    /// modifier key typed later in the word applies backward — "did" -> "đi",
    /// "thana" -> "thân". Sub-option of Quick Vietnamese: only active when
    /// `quick_vietnamese` is also on. Off by default; opted in from Settings.
    pub deferred_diacritics: bool,

    /// The last raw (lowercase) key typed, for double-press detection.
    last_raw_key: Option<char>,
    /// Raw letter keystrokes typed this session, with original case.
    raw_keystrokes: String,
    /// Whether a deferred transformation (đ or circumflex applied backward)
    /// fired in the current word. Needed because a bare deferred đ is invisible
    /// to `has_visible_transformation`, yet must still trigger revert/restore.
    deferred_transform: bool,
    /// After a mid-word backspace `raw_keystrokes` no longer matches the screen,
    /// so the inline English-word guard must not rebuild from it.
    inline_guard_disabled: bool,

    /// The syllable state at the moment of the most recent word-break.
    saved_buffer: Option<SyllableBuffer>,
    saved_raw_keystrokes: String,
    saved_deferred_transform: bool,
}

impl Default for TelexEngine {
    fn default() -> Self {
        TelexEngine::new()
    }
}

impl TelexEngine {
    pub fn new() -> TelexEngine {
        TelexEngine {
            buffer: SyllableBuffer::new(),
            is_vietnamese_mode: true,
            quick_vietnamese: false,
            deferred_diacritics: false,
            last_raw_key: None,
            raw_keystrokes: String::new(),
            deferred_transform: false,
            inline_guard_disabled: false,
            saved_buffer: None,
            saved_raw_keystrokes: String::new(),
            saved_deferred_transform: false,
        }
    }

    // MARK: - Main Entry Point

    /// Process a single keystroke.
    ///
    /// - `key`: the platform-neutral key classification.
    /// - `shift`: whether Shift is held.
    /// - `ctrl_or_cmd`: whether Ctrl (Windows) / Cmd or Ctrl (macOS) is held.
    /// - `alt`: whether Alt / Option is held.
    pub fn process_key(
        &mut self,
        key: KeyClass,
        shift: bool,
        ctrl_or_cmd: bool,
        alt: bool,
    ) -> EngineResult {
        // Modifier combos (Ctrl+C, etc.) always pass through and reset.
        if ctrl_or_cmd {
            self.reset_session();
            return EngineResult::PassThrough;
        }
        // Alt / Option combos pass through and reset.
        if alt {
            self.reset_session();
            return EngineResult::PassThrough;
        }

        match key {
            KeyClass::WordBreak => {
                // Word break: check for invalid syllable and restore if needed.
                if let Some(restore) = self.restore_if_invalid() {
                    // After an invalid-syllable restore the visible text is the
                    // raw keys, so we cannot reliably resume on backspace.
                    self.saved_buffer = None;
                    self.reset_session();
                    return restore;
                }
                // Save the completed syllable so the user can re-enter it by
                // pressing backspace to delete the word-break character.
                if !self.buffer.is_empty() {
                    self.saved_buffer = Some(self.buffer.clone());
                    self.saved_raw_keystrokes = self.raw_keystrokes.clone();
                    self.saved_deferred_transform = self.deferred_transform;
                } else {
                    self.saved_buffer = None;
                }
                self.reset_session();
                EngineResult::WordBreak
            }

            KeyClass::Backspace => {
                // If we just word-broke with a non-empty syllable, the user is
                // stepping back into that word — rehydrate the buffer.
                if self.buffer.is_empty() && self.saved_buffer.is_some() {
                    let saved = self.saved_buffer.take().unwrap();
                    self.buffer = saved;
                    self.raw_keystrokes = self.saved_raw_keystrokes.clone();
                    self.deferred_transform = self.saved_deferred_transform;
                    self.last_raw_key = self
                        .saved_raw_keystrokes
                        .chars()
                        .last()
                        .map(|c| c.to_ascii_lowercase());
                    return EngineResult::PassThrough;
                }
                self.handle_backspace()
            }

            KeyClass::Other => {
                // Any other key following a word-break discards the saved state.
                self.saved_buffer = None;
                if !self.is_vietnamese_mode {
                    return EngineResult::PassThrough;
                }
                // Non-letter key that isn't a word break — reset and pass through.
                self.reset_session();
                EngineResult::PassThrough
            }

            KeyClass::Letter(lower) => {
                // Starting/continuing a word discards any saved word-break state.
                self.saved_buffer = None;

                if !self.is_vietnamese_mode {
                    return EngineResult::PassThrough;
                }

                let ch = if shift { lower.to_ascii_uppercase() } else { lower };

                // What is currently on screen, before this keystroke.
                let screen_before = self.buffer.text();
                // Record the raw keystroke (with original case) for restoration.
                self.raw_keystrokes.push(ch);

                let result = self.process_letter(ch, shift);

                // Real-time English-word guard — part of Quick Vietnamese (kept
                // off in default mode to preserve exact Swift-engine parity). If
                // the composition is now a structurally invalid syllable carrying
                // a diacritic that no longer matches the raw keys, abandon it and
                // restore the literal keystrokes immediately — don't wait for the
                // word break. e.g. "huawei": "hua"+w -> "hưa" (valid), +e ->
                // "hưae" (invalid) -> restore "huawe", then +i -> "huawei".
                // There is no "hưae…" syllable, so the horn was never intended.
                // Because every prefix of a valid Vietnamese nucleus is itself
                // valid, real Vietnamese words never hit this mid-word — only
                // foreign/mixed input does. Runs here (not in process_letter) so
                // it also covers the tone-key and d-key paths.
                if self.quick_vietnamese
                    && (self.has_visible_transformation() || self.deferred_transform)
                    && !self.inline_guard_disabled
                    && !is_valid_syllable(&self.buffer)
                    && self.buffer.text() != self.raw_keystrokes
                {
                    let raw = self.raw_keystrokes.clone();
                    self.rebuild_as_literal(&raw);
                    return self.build_replacement(&screen_before, &raw);
                }

                result
            }
        }
    }

    /// Expand the word being composed if it is an abbreviation — called by the
    /// frontend when Tab ends a word, before `process_key`. Matches what is
    /// on screen first ("đc"), then the raw keys behind it ("omw", which Telex
    /// shows as "ơm"); the raw keys are skipped after a mid-word backspace,
    /// when they no longer describe the screen. On a match the word is
    /// forgotten (Backspace will not step back into it) and the result is a
    /// `Restore`; the frontend consumes the Tab rather than re-sending it.
    pub fn expand_abbreviation(&mut self, table: &Abbreviations) -> Option<EngineResult> {
        if self.buffer.is_empty() {
            return None;
        }
        let screen = self.buffer.text();
        let text = table.expand(&screen).or_else(|| {
            if self.inline_guard_disabled {
                None
            } else {
                table.expand(&self.raw_keystrokes)
            }
        })?;
        let backspaces = screen.chars().count();
        self.saved_buffer = None;
        self.reset_session();
        Some(EngineResult::Restore { backspaces, text })
    }

    /// Reset the syllable buffer and start fresh.
    pub fn reset_session(&mut self) {
        self.buffer.reset();
        self.last_raw_key = None;
        self.raw_keystrokes.clear();
        self.deferred_transform = false;
        self.inline_guard_disabled = false;
    }

    /// Enable/disable "Quick Vietnamese" (w-after-initial-consonant -> ư).
    /// Persists across `reset_session`, so it survives word breaks.
    pub fn set_quick_vietnamese(&mut self, on: bool) {
        self.quick_vietnamese = on;
    }

    /// Enable/disable "Deferred diacritics" (Bỏ dấu sau). The setting is stored
    /// independently but only takes effect while Quick Vietnamese is on.
    /// Persists across `reset_session`, so it survives word breaks.
    pub fn set_deferred_diacritics(&mut self, on: bool) {
        self.deferred_diacritics = on;
    }

    /// Whether deferred-diacritic behavior is currently active: it is a
    /// sub-option of Quick Vietnamese, inert without it.
    fn deferred_enabled(&self) -> bool {
        self.quick_vietnamese && self.deferred_diacritics
    }

    /// Whether the buffer currently holds exactly one valid syllable-initial
    /// consonant cluster and no vowels yet — the precondition for Quick
    /// Vietnamese turning a following `w` into `ư`. "gi" also qualifies: its
    /// 'i' is part of the initial, so "giw" -> "giư" (giữ, giữa, giường).
    fn is_quick_initial(&self) -> bool {
        if self.buffer.text().to_lowercase() == "gi" {
            return true;
        }
        if self.buffer.vowel_count() != 0 || self.buffer.is_empty() {
            return false;
        }
        matches!(
            self.buffer.text().to_lowercase().as_str(),
            "b" | "c" | "d" | "đ" | "g" | "h" | "l" | "m" | "n" | "r" | "s" | "t" | "v" | "x"
                | "ch" | "kh" | "ng" | "nh" | "ph" | "th" | "tr"
        )
    }

    // MARK: - Letter Processing

    fn process_letter(&mut self, ch: char, is_upper: bool) -> EngineResult {
        let lower = ch.to_ascii_lowercase();

        // Telex tone key (s, f, r, x, j, z).
        if let Some(tone) = telex_tone_key(lower) {
            if self.buffer.vowel_count() > 0 {
                if let Some(result) = self.handle_tone_key(lower, tone, is_upper) {
                    self.last_raw_key = Some(lower);
                    return result;
                }
            }
        }

        // d-stroke trigger (dd -> đ).
        if lower == 'd' {
            let result = self.handle_d_key(is_upper);
            self.last_raw_key = Some('d');
            return result;
        }

        // Vowel modifier trigger (aa, ee, oo, aw, ow, uw, w).
        if lower == 'w' || self.is_double_key_trigger(lower) {
            if let Some(result) = self.handle_vowel_modifier(lower, is_upper) {
                self.last_raw_key = Some(lower);
                return result;
            }
        }

        // Deferred double vowel ("Bỏ dấu sau"): an a/e/o typed after the final
        // consonant applies circumflex to the earlier same base vowel —
        // "thana" -> "thân", "viene" -> "viên". Adjacent doubles above always
        // win; this only fires where a plain append could never be Vietnamese.
        if self.deferred_enabled() && self.is_deferred_double_trigger(lower) {
            let result = self.handle_deferred_double(lower);
            self.last_raw_key = Some(lower);
            return result;
        }

        // Regular letter — add to buffer. Capture the pre-append text so a
        // re-check can compute a correct backspace-and-replace diff.
        let pre_append_text = self.buffer.text();
        let vi_char = ViChar::with(lower, VowelModifier::Plain, ToneMark::None, is_upper);
        self.buffer.append(vi_char);

        let mut transformed = false;

        // Forward "ươ" linking (Windows enhancement, not in the Swift engine):
        // an 'o' typed right after a horned 'ư' auto-takes the horn, because ư
        // and ơ always co-occur in Vietnamese (there is no valid "ư"+plain-"o").
        // This makes the "type uw first" style work: "thuwong" -> "thương",
        // "tuwongr" -> "tưởng". A later explicit 'w' on this 'o' confirms rather
        // than undoes the horn (see handle_vowel_modifier), so the canonical
        // two-'w' style "thuwowng" still lands on the same result.
        let last = self.buffer.count() - 1;
        if lower == 'o' && last >= 1 {
            let prev = self.buffer.chars[last - 1];
            if prev.base == 'u'
                && prev.modifier == VowelModifier::Horn
                && self.buffer.chars[last].modifier == VowelModifier::Plain
            {
                self.buffer.apply_modifier(VowelModifier::Horn, last);
                self.buffer.chars[last].auto_horn = true;
                transformed = true;
            }
        }

        // "uơ" only ends a syllable (thuở, huơ), so a letter after it means the
        // word was "ươ" all along: "thuơ" + n -> "thươn", on the way to "thương".
        if last >= 2 && self.allows_open_uo_horn() {
            let (u, o) = (self.buffer.chars[last - 2], self.buffer.chars[last - 1]);
            if u.base == 'u'
                && u.modifier == VowelModifier::Plain
                && o.base == 'o'
                && o.modifier == VowelModifier::Horn
            {
                self.buffer.apply_modifier(VowelModifier::Horn, last - 2);
                transformed = true;
            }
        }

        // After adding any letter, re-check tone placement. Matters for vowel
        // appends: "hos" -> "hó", then "a" -> "hoá" (tone moves to 2nd vowel).
        if self.buffer.current_tone != ToneMark::None {
            if let Some(current_tone_idx) = self.buffer.tone_index {
                if let Some(new_position) = find_tone_position(&self.buffer) {
                    if new_position != current_tone_idx {
                        self.buffer.move_tone(new_position);
                        transformed = true;
                    }
                }
            }
        }

        self.last_raw_key = Some(lower);
        if transformed {
            return self.build_replacement(&pre_append_text, &self.buffer.text());
        }
        EngineResult::PassThrough
    }

    /// Whether this initial consonant can take a final "uơ" (huơ, thuở, khuơ)
    /// rather than "ươ".
    fn allows_open_uo_horn(&self) -> bool {
        matches!(self.buffer.initial_consonant().as_str(), "h" | "th" | "kh")
    }

    /// Whether any character carries a visible diacritic transformation (a vowel
    /// modifier or a tone). A bare đ does not count — a vowel-less "đ" is a
    /// legitimate standalone result.
    fn has_visible_transformation(&self) -> bool {
        self.buffer
            .chars
            .iter()
            .any(|c| c.modifier != VowelModifier::Plain || c.tone != ToneMark::None)
    }

    /// Replace the buffer with the raw keystrokes as plain, unmodified letters,
    /// so the remainder of the word is composed literally. Used by the inline
    /// English-word guard once a transformation has proven to be a dead end.
    fn rebuild_as_literal(&mut self, raw: &str) {
        self.deferred_transform = false;
        self.buffer.reset();
        for c in raw.chars() {
            self.buffer.append(ViChar::with(
                c.to_ascii_lowercase(),
                VowelModifier::Plain,
                ToneMark::None,
                c.is_ascii_uppercase(),
            ));
        }
    }

    // MARK: - Tone Handling

    /// Handle a tone key press (s, f, r, x, j, z). Returns None to treat as a
    /// regular letter.
    fn handle_tone_key(&mut self, key: char, tone: ToneMark, is_upper: bool) -> Option<EngineResult> {
        // z key: remove existing tone.
        if tone == ToneMark::None {
            return self.handle_remove_tone();
        }

        // Same tone already applied -> undo it (double-press reversal).
        if self.buffer.current_tone == tone {
            return Some(self.undo_tone(key, is_upper));
        }

        // Only reinterpret the key as a tone mark when the syllable is
        // structurally valid Vietnamese (keeps English words literal).
        if !is_valid_syllable(&self.buffer) {
            return None;
        }

        let position = find_tone_position(&self.buffer)?;

        let old_text = self.buffer.text();
        self.buffer.apply_tone(tone, position);
        let new_text = self.buffer.text();
        Some(self.build_replacement(&old_text, &new_text))
    }

    /// Handle z key: remove existing tone mark.
    fn handle_remove_tone(&mut self) -> Option<EngineResult> {
        if self.buffer.current_tone == ToneMark::None {
            return None;
        }
        let old_text = self.buffer.text();
        self.buffer.apply_tone(ToneMark::None, 0); // index irrelevant for None
        let new_text = self.buffer.text();
        Some(self.build_replacement(&old_text, &new_text))
    }

    /// Undo a tone mark when the same tone key is pressed again ("as" -> "á", "ass" -> "as").
    fn undo_tone(&mut self, key: char, is_upper: bool) -> EngineResult {
        let old_text = self.buffer.text();
        self.buffer.apply_tone(ToneMark::None, 0);
        self.buffer
            .append(ViChar::with(key, VowelModifier::Plain, ToneMark::None, is_upper));
        let new_text = self.buffer.text();
        self.build_replacement(&old_text, &new_text)
    }

    // MARK: - D-Stroke Handling

    /// Handle the 'd' key. dd -> đ only syllable-initially.
    fn handle_d_key(&mut self, is_upper: bool) -> EngineResult {
        // dd -> đ only when the 'd' is the sole char so far (đ is syllable-initial).
        if let Some(last) = self.buffer.chars.last() {
            if last.base == 'd' && !last.has_dstroke && self.buffer.count() == 1 {
                let old_text = self.buffer.text();
                let idx = self.buffer.count() - 1;
                self.buffer.apply_dstroke(idx);
                let new_text = self.buffer.text();
                return self.build_replacement(&old_text, &new_text);
            }
        }

        // Deferred đ ("Bỏ dấu sau"): a later 'd' strokes the syllable-initial
        // 'd' — "did" -> "đi", "dend" -> "đen". Only when the buffer is already
        // a valid syllable, which both guarantees chars[0] is the (sole)
        // initial 'd' and keeps English fragments ("disable"+d, non-contiguous
        // vowels -> invalid) on the literal-append path below.
        if self.deferred_enabled()
            && !self.buffer.has_dstroke
            && self.buffer.count() > 1
            && self.buffer.chars[0].base == 'd'
            && !self.buffer.chars[0].has_dstroke
            && is_valid_syllable(&self.buffer)
        {
            let old_text = self.buffer.text();
            self.buffer.apply_dstroke(0);
            self.deferred_transform = true;
            let new_text = self.buffer.text();
            return self.build_replacement(&old_text, &new_text);
        }

        // Already has đ and typing another d -> undo (đd -> dd).
        if self.buffer.has_dstroke && self.last_raw_key == Some('d') {
            let old_text = self.buffer.text();
            self.buffer.remove_dstroke();
            // The escaped text is what the user wants — a deferred transform
            // no longer forces the guard/restore paths ("didd" stays "did").
            self.deferred_transform = false;
            self.buffer
                .append(ViChar::with('d', VowelModifier::Plain, ToneMark::None, is_upper));
            let new_text = self.buffer.text();
            return self.build_replacement(&old_text, &new_text);
        }

        // Regular d.
        self.buffer
            .append(ViChar::with('d', VowelModifier::Plain, ToneMark::None, is_upper));
        EngineResult::PassThrough
    }

    // MARK: - Vowel Modifier Handling

    /// Whether typing this char triggers a double-key modifier (aa->â, ee->ê, oo->ô).
    fn is_double_key_trigger(&self, ch: char) -> bool {
        match self.last_raw_key {
            None => false,
            Some(last) => last == ch && (ch == 'a' || ch == 'e' || ch == 'o'),
        }
    }

    /// Whether this a/e/o keystroke should apply a deferred circumflex to an
    /// earlier vowel. Requires a final consonant to already be present: from
    /// there an appended vowel could never form a Vietnamese syllable (nucleus
    /// contiguity), so reinterpreting the key loses no legitimate input. Open
    /// nuclei ("khoeo", "xoong") keep the normal append/adjacent behavior.
    ///
    /// One open-nucleus case does fire: the key repeats the vowel right before
    /// it, and only a tone key came between them — "lojo" -> "lộ", "vieje" ->
    /// "việ". No toned Vietnamese syllable ends in a doubled plain vowel, so
    /// nothing legitimate is lost here either.
    fn is_deferred_double_trigger(&self, ch: char) -> bool {
        if !matches!(ch, 'a' | 'e' | 'o') {
            return false;
        }
        let i = match self.buffer.last_index_of_base(ch) {
            Some(i) => i,
            None => return false,
        };
        let target = self.buffer.chars[i];
        if !target.is_vowel() || target.modifier != VowelModifier::Plain {
            return false;
        }
        let after_tone =
            i + 1 == self.buffer.count() && self.buffer.current_tone != ToneMark::None;
        (self.buffer.has_ending_consonant() || after_tone) && is_valid_syllable(&self.buffer)
    }

    /// Apply a deferred circumflex ("thana" -> "thân") and re-place the tone,
    /// since a circumflexed vowel attracts the mark ("muonso" -> "muốn").
    fn handle_deferred_double(&mut self, key: char) -> EngineResult {
        let target_idx = self.buffer.last_index_of_base(key).unwrap();
        let old_text = self.buffer.text();
        self.buffer.apply_modifier(VowelModifier::Circumflex, target_idx);
        self.deferred_transform = true;
        self.replace_tone();
        self.build_replacement(&old_text, &self.buffer.text())
    }

    /// Move an existing tone mark to where the current nucleus wants it.
    fn replace_tone(&mut self) {
        if self.buffer.current_tone == ToneMark::None {
            return;
        }
        if let (Some(current), Some(wanted)) =
            (self.buffer.tone_index, find_tone_position(&self.buffer))
        {
            if wanted != current {
                self.buffer.move_tone(wanted);
            }
        }
    }

    /// Handle vowel modifier keys. Returns None if no modification can be applied.
    fn handle_vowel_modifier(&mut self, key: char, is_upper: bool) -> Option<EngineResult> {
        // Escape hatch: a 'w' typed right after a 'ư' that was conjured from a
        // *lone* 'w' (standalone `w`->`ư`, or Quick Vietnamese `<init>w`->`<init>ư`)
        // reverts it to a literal 'w'. This keeps English/mixed fragments intact:
        // "w"+w -> "w", "tw"+w -> "tw" — instead of leaking a spurious 'u' ("tuw").
        if key == 'w' {
            if let Some(last) = self.buffer.chars.last().copied() {
                if last.base == 'u'
                    && last.modifier == VowelModifier::Horn
                    && last.tone == ToneMark::None
                    && last.bare_w
                {
                    let old_text = self.buffer.text();
                    self.buffer.remove_last();
                    self.buffer
                        .append(ViChar::with('w', VowelModifier::Plain, ToneMark::None, is_upper));
                    let new_text = self.buffer.text();
                    return Some(self.build_replacement(&old_text, &new_text));
                }
            }
        }

        // Escape: "ưa" + another 'w' reverts the horn, yielding literal "uaw".
        // The horn-u here was conjured by the "ua"+w rule below; since there is
        // no "ưă" syllable in Vietnamese, a 'w' at this point was never meant to
        // breve the 'a' — it's the user undoing the horn (double-press style).
        // e.g. "Huawei": "hua"+w -> "hưa", +w -> "huaw", then +e,+i -> "huawei".
        if key == 'w' {
            let n = self.buffer.chars.len();
            if n >= 2 {
                let a = self.buffer.chars[n - 1];
                let u = self.buffer.chars[n - 2];
                if a.base == 'a'
                    && a.modifier == VowelModifier::Plain
                    && a.tone == ToneMark::None
                    && u.base == 'u'
                    && u.modifier == VowelModifier::Horn
                    && u.tone == ToneMark::None
                {
                    let old_text = self.buffer.text();
                    self.buffer.remove_modifier(n - 2);
                    self.buffer
                        .append(ViChar::with('w', VowelModifier::Plain, ToneMark::None, is_upper));
                    let new_text = self.buffer.text();
                    return Some(self.build_replacement(&old_text, &new_text));
                }
            }
        }

        // Special case: "ua" + w -> "ưa" (horn on u, a stays plain).
        if key == 'w' && is_valid_syllable(&self.buffer) {
            if let Some(a_idx) = self.buffer.last_index_of_base('a') {
                if a_idx > 0 && self.buffer.chars[a_idx].modifier == VowelModifier::Plain {
                    let prev = self.buffer.chars[a_idx - 1];
                    let preceded_by_q = a_idx >= 2 && self.buffer.chars[a_idx - 2].base == 'q';
                    if prev.base == 'u' && prev.modifier == VowelModifier::Plain && !preceded_by_q {
                        let old_text = self.buffer.text();
                        self.buffer.apply_modifier(VowelModifier::Horn, a_idx - 1);
                        let new_text = self.buffer.text();
                        return Some(self.build_replacement(&old_text, &new_text));
                    }
                }
            }
        }

        // Try each modifier rule.
        for &(trigger, target, modifier) in TELEX_VOWEL_MODIFIERS {
            if trigger == key {
                if let Some(target_idx) = self.buffer.last_index_of_base(target) {
                    let current_mod = self.buffer.chars[target_idx].modifier;

                    // Already has this modifier -> undo (double-press reversal),
                    // EXCEPT: a 'w' on an 'o' whose horn was auto-applied by
                    // forward "ươ" linking is redundant confirmation, not an
                    // escape — consume it and keep the ơ. This lets the
                    // canonical two-'w' style ("thuwowng") converge with the
                    // "uw first" style ("thuwong").
                    if current_mod == modifier {
                        if target == 'o' && self.buffer.chars[target_idx].auto_horn {
                            self.buffer.chars[target_idx].auto_horn = false;
                            return Some(EngineResult::Replace {
                                backspaces: 0,
                                text: String::new(),
                            });
                        }
                        return Some(self.undo_vowel_modifier(key, target_idx, is_upper));
                    }

                    // No modifier yet -> apply, only if syllable is valid Vietnamese.
                    if current_mod == VowelModifier::Plain {
                        if !is_valid_syllable(&self.buffer) {
                            return None;
                        }
                        let old_text = self.buffer.text();
                        self.buffer.apply_modifier(modifier, target_idx);
                        // "uo" + w -> "ươ": propagate horn to a preceding unmodified
                        // 'u' (except after "qu", and in "thuở"/"huơ").
                        if modifier == VowelModifier::Horn && target == 'o' && target_idx > 0 {
                            let prev = self.buffer.chars[target_idx - 1];
                            let preceded_by_q =
                                target_idx >= 2 && self.buffer.chars[target_idx - 2].base == 'q';
                            if prev.base == 'u'
                                && prev.modifier == VowelModifier::Plain
                                && !preceded_by_q
                                && !(target_idx + 1 == self.buffer.count() && self.allows_open_uo_horn())
                            {
                                self.buffer.apply_modifier(VowelModifier::Horn, target_idx - 1);
                            }
                        }
                        // A modified vowel attracts the tone: "muojw" -> "mượ".
                        self.replace_tone();
                        let new_text = self.buffer.text();
                        return Some(self.build_replacement(&old_text, &new_text));
                    }
                }
            }
        }

        // Standalone 'w' -> 'ư' when there's no target vowel to modify.
        // Also allowed right after a syllable-initial đ ("ddw" -> "đư"), and —
        // with Quick Vietnamese on — right after any valid initial consonant
        // cluster ("tw" -> "tư", "chw" -> "chư").
        if key == 'w'
            && (self.buffer.is_empty()
                || (self.buffer.has_dstroke && self.buffer.vowel_count() == 0)
                || (self.quick_vietnamese && self.is_quick_initial()))
        {
            let mut vi_char = ViChar::with('u', VowelModifier::Horn, ToneMark::None, is_upper);
            // Mark it so a following 'w' can escape back to a literal 'w'.
            vi_char.bare_w = true;
            self.buffer.append(vi_char);
            return Some(EngineResult::Replace {
                backspaces: 0,
                text: vi_char.unicode().to_string(),
            });
        }

        None
    }

    /// Undo a vowel modifier when the same trigger is pressed again ("aa" -> "â", "aaa" -> "aa").
    fn undo_vowel_modifier(&mut self, key: char, target_index: usize, is_upper: bool) -> EngineResult {
        let old_text = self.buffer.text();
        self.buffer.remove_modifier(target_index);
        // Escaping a deferred circumflex ("thanaa" -> "thana") releases the
        // guard — unless a (possibly deferred, invisible) đ is still present.
        self.deferred_transform &= self.buffer.has_dstroke;
        self.buffer
            .append(ViChar::with(key, VowelModifier::Plain, ToneMark::None, is_upper));
        let new_text = self.buffer.text();
        self.build_replacement(&old_text, &new_text)
    }

    // MARK: - Backspace Handling

    fn handle_backspace(&mut self) -> EngineResult {
        // While the screen still shows exactly the keys typed, Backspace
        // deletes the last key, so the raw keystrokes stay exact — and an
        // abbreviation that Telex will change on screen ("omw" -> "ơm") can
        // still be matched by its keys after a typo is fixed.
        if !self.inline_guard_disabled && self.buffer.text() == self.raw_keystrokes {
            self.buffer.remove_last();
            self.raw_keystrokes.pop();
            return EngineResult::PassThrough;
        }
        self.buffer.remove_last();
        // Once the user corrects mid-word, we can't reconstruct the original
        // raw keystrokes, so disable the restore path for this session — and
        // the inline guard too, which would otherwise rebuild the visible word
        // from a now-partial raw string.
        self.raw_keystrokes.clear();
        self.inline_guard_disabled = true;
        EngineResult::PassThrough
    }

    // MARK: - Spelling Restore

    /// If the composed text diverged from the raw keystrokes and does not form a
    /// structurally valid syllable, return a restore result. None otherwise.
    fn restore_if_invalid(&self) -> Option<EngineResult> {
        if self.buffer.is_empty() {
            return None;
        }
        if self.raw_keystrokes.is_empty() {
            return None;
        }

        // Only restore when a tone or vowel-modifier transformation is visible.
        // (An adjacent-dd đ deliberately does NOT count — it only fires
        // syllable-initially and a vowel-less "đ" is legitimate on its own.
        // A DEFERRED transform does count, even a bare deferred đ.)
        if !self.has_visible_transformation() && !self.deferred_transform {
            return None;
        }

        // Don't restore if the syllable is structurally valid.
        if is_valid_syllable(&self.buffer) {
            return None;
        }

        // Nothing to fix if the screen already shows the raw keystrokes.
        let composed = self.buffer.text();
        if composed == self.raw_keystrokes {
            return None;
        }

        Some(EngineResult::Restore {
            backspaces: composed.chars().count(),
            text: self.raw_keystrokes.clone(),
        })
    }

    // MARK: - Replacement Building

    /// Build an `EngineResult::Replace` by comparing old and new buffer text.
    /// Calculates the minimum number of backspaces needed. All counts are in
    /// Unicode scalars (`chars()`), mirroring Swift's grapheme-safe `.count`
    /// for our single-scalar NFC output.
    fn build_replacement(&self, old_text: &str, new_text: &str) -> EngineResult {
        // Common prefix length (in chars).
        let common_prefix = old_text
            .chars()
            .zip(new_text.chars())
            .take_while(|(a, b)| a == b)
            .count();

        let old_len = old_text.chars().count();
        let backspaces = old_len - common_prefix;

        let new_suffix: String = new_text.chars().skip(common_prefix).collect();

        if backspaces == 0 && new_suffix.is_empty() {
            return EngineResult::PassThrough;
        }

        EngineResult::Replace {
            backspaces,
            text: new_suffix,
        }
    }
}
