//! jpk-compose: what JPKeyboard does with each key while you type.
//!
//! Platform front ends (the Windows hook, later macOS) translate OS key
//! events into [`Key`], call [`Composer::key`], and act on the [`Outcome`]:
//! let the key through, swallow it and redraw the overlay, or send committed
//! text to the app. Nothing reaches the app until a commit, so there is no
//! backspace counting. See docs/desktop-app-plan.md for the key spec.

use jpkcore::{Conversion, Engine, Kind};

/// Input auto-commits at this many typed characters, which keeps one
/// conversion well inside a keyboard hook's time budget. The words before the
/// last typed space are committed; the word being typed stays.
pub const MAX_INPUT: usize = 200;

/// Most characters of a word looked at to place a held-back space.
const PROBE: usize = 40;

/// A key, already mapped from the OS event (layout and Shift applied).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A printable ASCII character (letters, digits, punctuation).
    Char(char),
    Space,
    ShiftSpace,
    Backspace,
    CtrlBackspace,
    Enter,
    Escape,
    Tab,
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Not ours: deliver the key to the app unchanged.
    PassThrough,
    /// Swallowed; the overlay changed (or closed).
    Handled,
    /// Swallow the key, send `text` to the app, then the key itself again if
    /// `resend` (Enter after a commit still reaches the app).
    Commit { text: String, resend: bool },
}

/// What the overlay shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub words: Vec<Word>,
    /// The keys as typed.
    pub typed: String,
    /// Focused word (moved with ←/→); `None` = none shown.
    pub focus: Option<usize>,
    pub list: Option<List>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    pub text: String,
    pub space_before: bool,
    /// The engine is not sure (margin below its confidence threshold).
    pub unsure: bool,
    pub english: bool,
}

/// Candidate list for one word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List {
    pub word: usize,
    pub items: Vec<String>,
    pub selected: usize,
}

#[derive(Default)]
pub struct Composer {
    input: String,
    conv: Option<Conversion>,
    focus: Option<usize>,
    list: Option<List>,
    learned: bool,
    /// After an auto-commit at a typed space: the word typed before that
    /// space. Whether the space is written depends on the word after it.
    prev_word: Option<String>,
    /// The composition starts with that space when it is sent.
    lead_space: bool,
}

impl Composer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_composing(&self) -> bool {
        !self.input.is_empty()
    }

    /// True once after a pick or a switch taught the engine something (the
    /// front end should save the user dictionary soon).
    pub fn take_learned(&mut self) -> bool {
        std::mem::take(&mut self.learned)
    }

    /// Drop the composition without sending anything (focus moved to another
    /// window: the text can no longer go where it was typed).
    pub fn cancel(&mut self) -> bool {
        let was = self.is_composing();
        self.reset();
        was
    }

    /// The converted text, if composing; resets the composition. Used to
    /// commit before a shortcut, a click or turning Japanese off.
    pub fn take_commit(&mut self) -> Option<String> {
        if !self.is_composing() {
            return None;
        }
        let t = self.text();
        self.reset();
        Some(t)
    }

    pub fn key(&mut self, engine: &mut Engine, key: Key) -> Outcome {
        let printable = |c: char| c.is_ascii_graphic();
        if !self.is_composing() {
            return match key {
                Key::Char(c) if printable(c) => {
                    self.input.push(c);
                    self.reconvert(engine);
                    Outcome::Handled
                }
                _ => Outcome::PassThrough,
            };
        }
        if let Some(list) = self.list.as_mut() {
            let n = list.items.len().max(1);
            match key {
                Key::Up => {
                    list.selected = (list.selected + n - 1) % n;
                    return Outcome::Handled;
                }
                Key::Down | Key::Tab => {
                    list.selected = (list.selected + 1) % n;
                    return Outcome::Handled;
                }
                Key::Char(c @ '1'..='9') => {
                    let i = c as usize - '1' as usize;
                    if i < list.items.len() {
                        self.pick(engine, i);
                    }
                    return Outcome::Handled;
                }
                Key::Enter => {
                    let i = list.selected;
                    self.pick(engine, i);
                    return Outcome::Handled;
                }
                Key::Escape => {
                    self.list = None;
                    return Outcome::Handled;
                }
                // Any other key closes the list and acts normally.
                _ => self.list = None,
            }
        }
        match key {
            Key::Char(c) if printable(c) => {
                if self.input.chars().count() >= MAX_INPUT {
                    let all = self.text();
                    self.input.push(c);
                    let (text, rest, prev) = self.split_at_last_space(engine).unwrap_or((all, c.to_string(), None));
                    self.reset();
                    self.input = rest;
                    self.prev_word = prev;
                    self.reconvert(engine);
                    return Outcome::Commit { text, resend: false };
                }
                self.input.push(c);
                self.focus = None;
                self.reconvert(engine);
                Outcome::Handled
            }
            Key::Char(_) => Outcome::Handled,
            Key::Space => {
                self.input.push(' ');
                self.focus = None;
                self.reconvert(engine);
                Outcome::Handled
            }
            Key::ShiftSpace => {
                self.switch_language(engine);
                Outcome::Handled
            }
            Key::Backspace => {
                self.input.pop();
                self.after_delete(engine);
                Outcome::Handled
            }
            Key::CtrlBackspace => {
                self.delete_word();
                self.after_delete(engine);
                Outcome::Handled
            }
            Key::Enter => {
                let text = self.text();
                self.reset();
                Outcome::Commit { text, resend: true }
            }
            Key::Escape => {
                self.reset();
                Outcome::Handled
            }
            Key::Tab | Key::Down => {
                self.open_list();
                Outcome::Handled
            }
            Key::Up => Outcome::Handled,
            Key::Left => {
                let n = self.word_count();
                if n > 0 {
                    let cur = self.focus.unwrap_or(n);
                    self.focus = Some(cur.saturating_sub(1));
                }
                Outcome::Handled
            }
            Key::Right => {
                let n = self.word_count();
                self.focus = match self.focus {
                    Some(f) if f + 1 < n => Some(f + 1),
                    _ => None,
                };
                Outcome::Handled
            }
        }
    }

    pub fn view(&self) -> Option<View> {
        let conv = self.conv.as_ref()?;
        let mut words = Vec::with_capacity(conv.segments.len());
        let text = conv.text.as_str();
        let mut pos = 0;
        for seg in &conv.segments {
            let space_before = text[pos..].starts_with(' ');
            if space_before {
                pos += 1;
            }
            if text[pos..].starts_with(seg.text.as_str()) {
                pos += seg.text.len();
            }
            words.push(Word { text: seg.text.clone(), space_before, unsure: false, english: seg.kind.is_word_lang() });
        }
        for (i, w) in words.iter_mut().enumerate() {
            w.unsure = really_unsure(conv, i);
        }
        Some(View { words, typed: self.input.clone(), focus: self.focus, list: self.list.clone() })
    }

    // ---- internals ----

    fn text(&self) -> String {
        self.lead(self.conv.as_ref().map_or(self.input.as_str(), |c| c.text.as_str()))
    }

    /// Cut at the last typed space: the converted text before it, the keys
    /// after it, and the word before it (see `prev_word`). `None` when there
    /// is no space to cut at (Japanese typed as one stream).
    fn split_at_last_space(&self, engine: &Engine) -> Option<(String, String, Option<String>)> {
        let cut = self.input.trim_end().rfind(' ')?;
        let (left, rest) = (self.input[..cut].trim_end(), &self.input[cut + 1..]);
        let conv = engine.convert(&self.input, false);
        let text = self.lead(conv.text[..segment_offset(&conv, left)?].trim_end());
        // Japanese punctuation never takes a space after it.
        let prev = (!text.ends_with(['、', '。', '！', '？'])).then(|| {
            let word = left.rsplit(' ').next().unwrap_or(left);
            word[word.len().saturating_sub(PROBE)..].to_string()
        });
        Some((text, rest.to_string(), prev))
    }

    /// `text` with the space held back by the last auto-commit.
    fn lead(&self, text: &str) -> String {
        format!("{}{text}", if self.lead_space { " " } else { "" })
    }

    fn reset(&mut self) {
        self.input.clear();
        self.conv = None;
        self.focus = None;
        self.list = None;
        self.prev_word = None;
        self.lead_space = false;
    }

    fn reconvert(&mut self, engine: &Engine) {
        if let Some(prev) = &self.prev_word {
            // Convert just the two words around the held-back space.
            let next = self.input.split(' ').next().unwrap_or_default();
            let conv = engine.convert(&format!("{prev} {}", &next[..next.len().min(PROBE)]), false);
            self.lead_space = segment_offset(&conv, prev).is_some_and(|p| conv.text[..p].ends_with(' '));
        }
        self.conv = Some(engine.convert(&self.input, true));
        let n = self.word_count();
        if self.focus.is_some_and(|f| f >= n) {
            self.focus = None;
        }
    }

    fn after_delete(&mut self, engine: &Engine) {
        if self.input.trim().is_empty() {
            self.reset();
        } else {
            self.reconvert(engine);
        }
    }

    fn word_count(&self) -> usize {
        self.conv.as_ref().map_or(0, |c| c.segments.len())
    }

    /// The word a list or a language switch applies to: the focused one, else
    /// the unsure word the engine is least sure about (smallest margin; the
    /// later one on a tie), else the last word that isn't punctuation.
    fn target_word(&self) -> Option<usize> {
        let conv = self.conv.as_ref()?;
        if let Some(f) = self.focus {
            return Some(f);
        }
        let segs = &conv.segments;
        segs.iter()
            .enumerate()
            .filter(|(i, s)| s.kind != Kind::Sym && really_unsure(conv, *i))
            .min_by_key(|(i, s)| (s.margin, std::cmp::Reverse(*i)))
            .map(|(i, _)| i)
            .or_else(|| segs.iter().rposition(|s| s.kind != Kind::Sym))
    }

    fn open_list(&mut self) {
        let Some(w) = self.target_word() else { return };
        let seg = &self.conv.as_ref().unwrap().segments[w];
        // English word: its Japanese reading is the likely alternative, so it
        // comes second. Japanese word: other kanji come first and the English
        // version last (Shift+Space switches language directly).
        let mut items: Vec<String> = vec![seg.text.clone()];
        let flip = seg.flip.clone().filter(|f| *f != seg.text);
        if seg.kind.is_word_lang() {
            items.extend(flip.clone());
        }
        for c in &seg.candidates {
            if !items.contains(c) && Some(c) != flip.as_ref() && items.len() < 9 {
                items.push(c.clone());
            }
        }
        if !seg.kind.is_word_lang() {
            if let Some(f) = flip {
                if items.len() == 9 {
                    items.pop();
                }
                items.push(f);
            }
        }
        let selected = if items.len() > 1 { 1 } else { 0 };
        self.focus = Some(w);
        self.list = Some(List { word: w, items, selected });
    }

    fn pick(&mut self, engine: &mut Engine, i: usize) {
        let Some(list) = self.list.take() else { return };
        let (Some(conv), Some(item)) = (self.conv.as_ref(), list.items.get(i)) else { return };
        let seg = &conv.segments[list.word];
        if *item != seg.text {
            let (s, e) = (seg.start, seg.end);
            engine.learn(&self.input, s, e, item);
            self.learned = true;
            self.reconvert(engine);
        }
    }

    fn switch_language(&mut self, engine: &mut Engine) {
        let Some(w) = self.target_word() else { return };
        let seg = &self.conv.as_ref().unwrap().segments[w];
        let Some(flip) = seg.flip.clone() else { return };
        let (s, e) = (seg.start, seg.end);
        engine.learn(&self.input, s, e, &flip);
        self.learned = true;
        self.reconvert(engine);
    }

    /// Ctrl+Backspace: drop trailing spaces, then the last word as typed.
    fn delete_word(&mut self) {
        if self.input.ends_with(' ') {
            let t = self.input.trim_end().len();
            self.input.truncate(t);
            return;
        }
        let Some(conv) = self.conv.as_ref() else { return };
        let Some(last) = conv.segments.last() else { return };
        // Segment positions count typed characters without spaces.
        let mut k = 0;
        let mut cut = self.input.len();
        for (i, c) in self.input.char_indices() {
            if c == ' ' {
                continue;
            }
            if k == last.start {
                cut = i;
                break;
            }
            k += 1;
        }
        self.input.truncate(cut);
        let t = self.input.trim_end().len();
        self.input.truncate(t);
    }
}

/// Unsure, and the runner-up would really change the text. The engine also
/// flags words whose competitor is the same text split differently
/// (お願い+し+ます vs お願いします); those are not worth the user's attention.
fn really_unsure(conv: &Conversion, i: usize) -> bool {
    let seg = &conv.segments[i];
    if seg.confident {
        return false;
    }
    let (Some(alt), Some((a, b))) = (&seg.runner_up, seg.runner_up_span) else { return true };
    let same: String = conv.segments.iter().filter(|s| s.start >= a && s.end <= b).map(|s| s.text.as_str()).collect();
    same != *alt
}

/// Byte offset in `conv.text` of the word that starts right after the typed
/// keys `left`; a space the conversion puts before that word is included.
fn segment_offset(conv: &Conversion, left: &str) -> Option<usize> {
    // Segment positions don't count spaces.
    let at = left.chars().filter(|c| *c != ' ').count();
    let mut pos = 0;
    for seg in &conv.segments {
        if conv.text[pos..].starts_with(' ') {
            pos += 1;
        }
        if seg.start == at {
            return (pos > 0).then_some(pos);
        }
        if !conv.text[pos..].starts_with(seg.text.as_str()) {
            return None;
        }
        pos += seg.text.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    /// Tests need the real engine data; they are skipped when it is missing.
    fn engine() -> Option<Engine> {
        static DIR: OnceLock<PathBuf> = OnceLock::new();
        let dir = DIR.get_or_init(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../mixed/data"));
        jpkcore::loader::load_engine(dir).ok()
    }

    /// The engine for the Vietnamese + Japanese pair, loaded like the app does.
    fn engine_vi() -> Option<Engine> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../mixed/data");
        jpkcore::loader::load_engine_pair(&dir, jpkcore::WordLang::Vietnamese).ok()
    }

    #[test]
    fn vi_pair_telex_with_japanese_term() {
        let Some(mut e) = engine_vi() else { return };
        let mut c = Composer::new();
        typ(&mut c, &mut e, "Hoom nay tooi cos kaigi lucs 3 giowf.");
        let out = c.key(&mut e, Key::Enter);
        assert_eq!(out, Outcome::Commit { text: "Hôm nay tôi có 会議 lúc 3 giờ.".into(), resend: true });
    }

    #[test]
    fn vi_pair_vni_digits_and_unmarked() {
        let Some(mut e) = engine_vi() else { return };
        let mut c = Composer::new();
        typ(&mut c, &mut e, "To6i d9i ve62 nha2");
        assert_eq!(c.take_commit().as_deref(), Some("Tôi đi về nhà"));
        typ(&mut c, &mut e, "toi khong biet no o dau");
        assert_eq!(c.take_commit().as_deref(), Some("toi khong biet no o dau"));
    }

    #[test]
    fn vi_pair_one_word_message_stays_vietnamese() {
        let Some(mut e) = engine_vi() else { return };
        let mut c = Composer::new();
        // Alone, these short unmarked words used to become だ, お, の.
        for w in ["da", "o", "no", "se."] {
            typ(&mut c, &mut e, w);
            assert_eq!(c.take_commit().as_deref(), Some(w));
        }
        // A Japanese word that is no Vietnamese syllable still converts.
        typ(&mut c, &mut e, "desu");
        assert_eq!(c.take_commit().as_deref(), Some("です"));
    }

    #[test]
    fn vi_pair_spaced_japanese_is_not_telex() {
        let Some(mut e) = engine_vi() else { return };
        let mut c = Composer::new();
        // mori, sora, sono read as Telex mỏi, sỏa, sôn; between Japanese
        // words they must stay Japanese, and ", " after Japanese is 、.
        typ(&mut c, &mut e, "kanojo ha, mori no naka wo arui ta.");
        assert_eq!(c.take_commit().as_deref(), Some("彼女は、森の中を歩いた。"));
        typ(&mut c, &mut e, "kanojo ha sora wo miage ta.");
        assert_eq!(c.take_commit().as_deref(), Some("彼女は空を見上げた。"));
        // Vietnamese Telex keeps its marks.
        typ(&mut c, &mut e, "tooi muoosn ddi");
        assert_eq!(c.take_commit().as_deref(), Some("tôi muốn đi"));
    }

    #[test]
    fn vi_pair_words_touching_punctuation() {
        let Some(mut e) = engine_vi() else { return };
        for (keys, want) in [
            ("nuts 'Luwu thay ddooir' dichj", "nút 'Lưu thay đổi' dịch"),
            ("luoon nhes.\"*", "luôn nhé.\"*"),
            ("suwj ddoongj`", "sự động`"),
            ("daily stand-up", "daily stand-up"),
            ("saved automatically' nhes", "saved automatically' nhé"),
            // Romaji running on through the punctuation stays Japanese.
            ("ra-men", "ラーメン"),
            ("sora,mori", "空、森"),
        ] {
            let mut c = Composer::new();
            typ(&mut c, &mut e, keys);
            assert_eq!(c.take_commit().as_deref(), Some(want));
        }
    }

    #[test]
    fn vi_pair_keeps_english_words() {
        let Some(mut e) = engine_vi() else { return };
        let mut c = Composer::new();
        // engine and machine read as romaji (演技ね, マチネ); as English words
        // of 5+ letters they stay as typed.
        typ(&mut c, &mut e, "toi sua engine");
        assert_eq!(c.take_commit().as_deref(), Some("toi sua engine"));
        typ(&mut c, &mut e, "Machine nay");
        assert_eq!(c.take_commit().as_deref(), Some("Machine nay"));
        // Japanese loanwords still convert.
        typ(&mut c, &mut e, "kimono");
        assert_eq!(c.take_commit().as_deref(), Some("着物"));
    }

    #[test]
    fn vi_pair_shift_space_flips_a_word() {
        let Some(mut e) = engine_vi() else { return };
        let mut c = Composer::new();
        typ(&mut c, &mut e, "chao toi");
        let before = c.view().unwrap().words.last().unwrap().text.clone();
        assert_eq!(before, "toi");
        c.key(&mut e, Key::Left);
        c.key(&mut e, Key::ShiftSpace);
        let after = c.view().unwrap().words.last().unwrap().text.clone();
        assert_ne!(after, "toi", "Shift+Space should turn the word into Japanese");
        // The focus stays on the word, so Shift+Space again flips it back.
        c.key(&mut e, Key::ShiftSpace);
        assert_eq!(c.view().unwrap().words.last().unwrap().text, "toi");
    }

    fn typ(c: &mut Composer, e: &mut Engine, s: &str) {
        for ch in s.chars() {
            let k = if ch == ' ' { Key::Space } else { Key::Char(ch) };
            assert_ne!(c.key(e, k), Outcome::PassThrough, "key {ch:?} passed through");
        }
    }

    #[test]
    fn keys_pass_through_when_idle() {
        let Some(mut e) = engine() else { return };
        let mut c = Composer::new();
        for k in [Key::Enter, Key::Space, Key::Backspace, Key::Tab, Key::Left, Key::Escape] {
            assert_eq!(c.key(&mut e, k), Outcome::PassThrough);
        }
        assert!(c.view().is_none());
    }

    #[test]
    fn enter_commits_mixed_text_and_resends() {
        let Some(mut e) = engine() else { return };
        let mut c = Composer::new();
        typ(&mut c, &mut e, "ashitanomeetingha10jikaradesu.");
        assert!(c.view().is_some());
        let out = c.key(&mut e, Key::Enter);
        assert_eq!(out, Outcome::Commit { text: "明日のmeetingは10時からです。".into(), resend: true });
        assert!(!c.is_composing());
        assert!(c.view().is_none());
    }

    #[test]
    fn english_sentence_stays_english() {
        let Some(mut e) = engine() else { return };
        let mut c = Composer::new();
        typ(&mut c, &mut e, "Can you review my PR? Thanks!");
        assert_eq!(c.take_commit().as_deref(), Some("Can you review my PR? Thanks!"));
    }

    #[test]
    fn backspace_to_empty_closes() {
        let Some(mut e) = engine() else { return };
        let mut c = Composer::new();
        typ(&mut c, &mut e, "ab");
        c.key(&mut e, Key::Backspace);
        c.key(&mut e, Key::Backspace);
        assert!(!c.is_composing());
        assert!(c.view().is_none());
        assert_eq!(c.key(&mut e, Key::Backspace), Outcome::PassThrough);
    }

    #[test]
    fn ctrl_backspace_removes_last_word() {
        let Some(mut e) = engine() else { return };
        let mut c = Composer::new();
        typ(&mut c, &mut e, "please review it");
        c.key(&mut e, Key::CtrlBackspace);
        assert_eq!(c.view().unwrap().typed, "please review");
        c.key(&mut e, Key::Space);
        c.key(&mut e, Key::CtrlBackspace);
        assert_eq!(c.view().unwrap().typed, "please review");
    }

    #[test]
    fn escape_cancels() {
        let Some(mut e) = engine() else { return };
        let mut c = Composer::new();
        typ(&mut c, &mut e, "kyouha");
        assert_eq!(c.key(&mut e, Key::Escape), Outcome::Handled);
        assert!(!c.is_composing());
    }

    #[test]
    fn view_words_rebuild_the_text() {
        let Some(mut e) = engine() else { return };
        let mut c = Composer::new();
        typ(&mut c, &mut e, "konoissuehaashitamadenifixshimasu. Thanks for the help!");
        let v = c.view().unwrap();
        let rebuilt: String = v.words.iter().map(|w| format!("{}{}", if w.space_before { " " } else { "" }, w.text)).collect();
        assert_eq!(Some(rebuilt), c.take_commit());
    }

    #[test]
    fn view_words_rebuild_text_with_a_dash() {
        let Some(mut e) = engine() else { return };
        let mut c = Composer::new();
        typ(&mut c, &mut e, "the strap - with one hand, a late-night call");
        let v = c.view().unwrap();
        let rebuilt: String = v.words.iter().map(|w| format!("{}{}", if w.space_before { " " } else { "" }, w.text)).collect();
        assert_eq!(rebuilt, "the strap - with one hand, a late-night call");
        assert_eq!(Some(rebuilt), c.take_commit());
    }

    #[test]
    fn list_pick_changes_the_word() {
        let Some(mut e) = engine() else { return };
        let mut c = Composer::new();
        typ(&mut c, &mut e, "kinou");
        let before = c.view().unwrap().words[0].text.clone();
        c.key(&mut e, Key::Tab);
        let list = c.view().unwrap().list.expect("list open");
        assert_eq!(list.items[0], before);
        let want = list.items[list.selected].clone();
        assert_ne!(want, "kinou", "a Japanese word's first alternative is another kanji, not English");
        assert_eq!(list.items.last().map(String::as_str), Some("kinou"), "English version listed last");
        c.key(&mut e, Key::Enter); // picks, does not commit
        assert!(c.is_composing());
        assert_eq!(c.view().unwrap().words[0].text, want);
        assert!(c.take_learned());
    }

    #[test]
    fn shift_space_switches_language() {
        let Some(mut e) = engine() else { return };
        let mut c = Composer::new();
        // と is the unsure word, so Shift+Space targets it without moving focus.
        typ(&mut c, &mut e, "meetingtolunch");
        assert_eq!(c.view().unwrap().words[1].text, "と");
        c.key(&mut e, Key::ShiftSpace);
        assert_eq!(c.take_commit().as_deref(), Some("meeting to lunch"));
        assert!(c.take_learned());
    }

    #[test]
    fn tab_targets_the_word_that_can_really_change() {
        let Some(mut e) = engine() else { return };
        let mut c = Composer::new();
        typ(&mut c, &mut e, "kinounobugwofixshitekara, reviewwoonegaishimasu.");
        let v = c.view().unwrap();
        let unsure: Vec<&str> = v.words.iter().filter(|w| w.unsure).map(|w| w.text.as_str()).collect();
        assert_eq!(unsure, ["昨日"], "only 昨日 has a real alternative");
        c.key(&mut e, Key::Tab);
        assert_eq!(c.view().unwrap().list.unwrap().items[0], "昨日");
    }

    /// Type `keys` and return everything sent to the app, plus the rest.
    fn stream(e: &mut Engine, keys: &str) -> (String, usize) {
        let mut c = Composer::new();
        let (mut sent, mut commits) = (String::new(), 0);
        for k in keys.chars() {
            if let Outcome::Commit { text, .. } = c.key(e, if k == ' ' { Key::Space } else { Key::Char(k) }) {
                sent += &text;
                commits += 1;
            }
        }
        (sent + &c.take_commit().unwrap_or_default(), commits)
    }

    #[test]
    fn auto_commit_keeps_words_and_spaces() {
        let en = "Please review the project platform - the late-night escalators near the station today";
        let vi = "Hoom nay tooi ddi lamf vieecj cungf vowis anh em trong coong ty vaf uoongs caf phee suwax ddas";
        let want = "Hôm nay tôi đi làm việc cùng với anh em trong công ty và uống cà phê sữa đá";
        // Shift the cut across a word, letter by letter.
        if let Some(mut e) = engine() {
            for pad in 0..12 {
                let keys = format!("{} {en} {en} {en}", "1".repeat(pad + 1));
                assert_eq!(stream(&mut e, &keys), (keys.clone(), 1));
            }
        }
        if let Some(mut e) = engine_vi() {
            for pad in 0..12 {
                let x = "1".repeat(pad + 1);
                let (got, commits) = stream(&mut e, &format!("{x} {vi} {vi} {vi}"));
                assert_eq!((got, commits), (format!("{x} {want} {want} {want}"), 1));
            }
        }
    }

    #[test]
    fn auto_commit_at_limit() {
        let Some(mut e) = engine() else { return };
        let mut c = Composer::new();
        for _ in 0..MAX_INPUT {
            c.key(&mut e, Key::Char('a'));
        }
        match c.key(&mut e, Key::Char('b')) {
            Outcome::Commit { resend: false, text } => assert!(!text.is_empty()),
            o => panic!("expected auto-commit, got {o:?}"),
        }
        assert_eq!(c.view().unwrap().typed, "b");
    }
}
