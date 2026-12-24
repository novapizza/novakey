//! jpk-compose: what the Japanese pairs do with each key while you type.
//!
//! They work like English + Vietnamese: letters go straight into the app, and
//! when the keys turn out to mean something else the text is corrected with
//! backspaces. What the app shows is always exactly what stays there, so Enter,
//! a click or a shortcut has nothing left to insert.
//!
//! Platform front ends (the Windows hook, later macOS) translate OS key events
//! into [`Key`], call [`Composer::key`], and act on the [`Outcome`].

use std::cell::RefCell;
use std::sync::Arc;

use jpkcore::{Conversion, Engine, Kind, WordLang};

/// The composer looks at this many typed characters. It bounds what one key can
/// cost (about a millisecond) and how far back a correction can reach.
const MAX_KEYS: usize = 100;
/// How many of them stay open to correction when it has to let go of some.
const KEEP_KEYS: usize = 50;
/// In spaced text, words further back than this many spaces are settled.
const OPEN_WORDS: usize = 4;
/// Conversions remembered: the text before the word being typed is asked for
/// again with every letter.
const REMEMBERED: usize = 8;
/// Backspace looks this many keys back for the ones behind the last character.
const LAST_CHAR_KEYS: usize = 6;
/// Most rows in the choice list: they are picked with 1 to 9.
const MAX_ITEMS: usize = 9;

/// A key, already mapped from the OS event (layout and Shift applied).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A printable ASCII character (letters, digits, punctuation).
    Char(char),
    Space,
    ShiftSpace,
    Backspace,
    Enter,
    Escape,
    Tab,
    Left,
    Right,
    Up,
    Down,
}

/// What the front end does with the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The app gets the key and does what it always does with it.
    PassThrough,
    /// The app must not get the key; its text stays as it is.
    Handled,
    /// The app must not get the key, but `backspaces` and then `text`.
    Edit { backspaces: usize, text: String },
}

/// The choices for one word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List {
    /// The first is what the app shows now.
    pub items: Vec<String>,
    pub selected: usize,
    /// Index of the word in the conversion.
    word: usize,
}

#[derive(Default)]
pub struct Composer {
    /// The keys behind the text being composed, and some before it as context.
    keys: String,
    /// Text typed with `keys[..fixed]` is never touched again.
    fixed: usize,
    /// What the app shows for `keys[fixed..]`.
    screen: String,
    list: Option<List>,
    learned: bool,
    /// The last word was just switched by hand, so the guard leaves it alone.
    switched: bool,
    /// Letters stay as typed until `release` (see `hold`).
    held: bool,
    /// Recent conversions, newest last.
    recent: RefCell<Vec<(String, Arc<Conversion>)>>,
}

impl Composer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_composing(&self) -> bool {
        !self.keys.is_empty()
    }

    pub fn list(&self) -> Option<&List> {
        self.list.as_ref()
    }

    /// True once after a pick or a switch taught the engine something (the
    /// front end should save the user dictionary soon).
    pub fn take_learned(&mut self) -> bool {
        std::mem::take(&mut self.learned)
    }

    /// Forget the text being composed. It stays in the app as it is.
    pub fn end(&mut self) {
        self.keys.clear();
        self.screen.clear();
        self.fixed = 0;
        self.list = None;
        self.held = false;
        self.switched = false;
        self.recent.borrow_mut().clear();
    }

    /// Leave letters as typed for now: the front end does not know yet whether
    /// this is a password field.
    pub fn hold(&mut self) {
        self.held = true;
    }

    /// It is not. The next key converts what was typed meanwhile.
    pub fn allow(&mut self) {
        self.held = false;
    }

    /// `allow`, without waiting for the next key.
    pub fn release(&mut self, engine: &Engine) -> Outcome {
        if !std::mem::take(&mut self.held) || !self.is_composing() {
            return Outcome::Handled;
        }
        self.update(engine, None)
    }

    pub fn key(&mut self, engine: &mut Engine, key: Key) -> Outcome {
        if self.list.is_some() {
            if let Some(outcome) = self.list_key(engine, key) {
                return outcome;
            }
            self.list = None; // any other key closes the list and acts normally
        }
        match key {
            Key::Char(c) if c.is_ascii_graphic() => self.typed(engine, c),
            _ if !self.is_composing() => Outcome::PassThrough,
            // Two spaces in a row are layout, not words.
            Key::Space if self.keys.ends_with(' ') => self.leave(),
            Key::Space => self.typed(engine, ' '),
            Key::ShiftSpace => match self.switch_language(engine) {
                Some(outcome) => outcome,
                None if self.keys.ends_with(' ') => self.leave(),
                None => self.typed(engine, ' '),
            },
            Key::Backspace => self.backspace(engine),
            Key::Tab if self.open_list(engine) => Outcome::Handled,
            _ => self.leave(),
        }
    }

    // ---- internals ----

    /// The key is the app's, and the text before it is finished.
    fn leave(&mut self) -> Outcome {
        self.end();
        Outcome::PassThrough
    }

    fn typed(&mut self, engine: &Engine, c: char) -> Outcome {
        let starts_token = self.keys.chars().last().is_none_or(|p| !p.is_ascii_alphanumeric());
        self.keys.push(c);
        self.switched = false;
        let old = self.screen.clone();
        let outcome = self.update(engine, Some(c));
        // Editors add the closing one by themselves. Typing an opening one again
        // would add another, so nothing up to here may be corrected any more.
        if matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '`') || (c == '\'' && starts_token) {
            self.fixed = self.keys.len();
            self.screen.clear();
        } else if c == ' ' {
            if let Some((space, _)) = self.keys.rmatch_indices(' ').nth(OPEN_WORDS) {
                let conv = self.convert(engine, &self.keys);
                let settled = text_offset(&conv, &self.keys[..space]) - text_offset(&conv, &self.keys[..self.fixed.min(space)]);
                // Not while it is still changing.
                if old.as_bytes().starts_with(&self.screen.as_bytes()[..settled]) {
                    self.fix(&conv, space);
                }
            }
        }
        self.shorten(engine);
        outcome
    }

    /// Make the app show what the keys mean now. `typed` is the character the
    /// pressed key would insert by itself.
    fn update(&mut self, engine: &Engine, typed: Option<char>) -> Outcome {
        let new = self.render(engine, &self.keys);
        let old = std::mem::replace(&mut self.screen, new);
        let new = &self.screen;
        if typed.is_some_and(|c| new.strip_prefix(old.as_str()).is_some_and(|rest| rest.chars().eq([c]))) {
            return Outcome::PassThrough;
        }
        if *new == old {
            return Outcome::Handled;
        }
        let same: usize = old.chars().zip(new.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum();
        Outcome::Edit { backspaces: old[same..].chars().count(), text: new[same..].to_string() }
    }

    /// What the app should show for `keys[fixed..]`. A space typed last counts:
    /// it goes only when Japanese follows.
    fn render(&self, engine: &Engine, keys: &str) -> String {
        if self.held {
            return keys[self.fixed..].to_string();
        }
        let (keys, waiting) = keys.split_at(self.settled(engine, keys));
        let conv = self.convert(engine, keys);
        let from = text_offset(&conv, &self.keys[..self.fixed.min(keys.len())]);
        let mut text = conv.text[from..].to_string();
        if keys.ends_with(' ') && keys.len() > self.fixed {
            text.push(' ');
        }
        text + waiting
    }

    /// The guard, as in English + Vietnamese: letters stay as typed until they
    /// are known to mean something else. Returns how many of `keys` to convert;
    /// the rest is an unfinished word that must not change the text before it.
    fn settled(&self, engine: &Engine, keys: &str) -> usize {
        let all = keys.len();
        let start = keys.rfind(|c: char| !c.is_ascii_alphabetic()).map_or(0, |i| i + 1).max(self.fixed);
        let word = &keys[start..];
        if word.is_empty() || self.switched {
            return all;
        }
        let vietnamese = engine.word_lang == WordLang::Vietnamese && jpkcore::viet::decode(word).is_some();
        // No Japanese word starts with ん: Nguyen is a name.
        let b = word.as_bytes();
        let alone = start == 0 || keys[..start].ends_with(' ');
        if alone && !vietnamese && b.len() > 1 && b[0].eq_ignore_ascii_case(&b'n') && !b"aiueony'".contains(&b[1].to_ascii_lowercase()) {
            return start;
        }
        // After an English or Vietnamese word, what can still become an English
        // word is one, until a space ends it: "demo" is not でも, nor "to" と.
        let spaced = keys[..start].ends_with(' ');
        let after_word = |engine: &Engine| {
            let before = self.convert(engine, &keys[..start]);
            let kind = before.segments.iter().rev().find(|s| s.kind != Kind::Sym).map(|s| s.kind);
            kind.is_some_and(|k| k.is_word_lang() || k == Kind::Lit)
        };
        if spaced && !vietnamese && engine.begins_english(word) && after_word(engine) {
            return start;
        }
        // A consonant with no vowel yet is no kana: 明日 + t stays 明日t. Unless
        // it completes an English word (bug, meet), or n ends a word as ん.
        let kana = word.trim_end_matches(|c: char| c.is_ascii_lowercase() && !"aiueo".contains(c));
        let (waiting, end) = (&word[kana.len()..], start + kana.len());
        if waiting.is_empty() || kana.is_empty() || waiting.len() > 3 {
            return all;
        }
        let before = self.convert(engine, &keys[..end]);
        if !before.segments.last().is_some_and(|s| matches!(s.kind, Kind::Ja | Kind::Kana)) {
            return all;
        }
        let now = self.convert(engine, keys);
        let words = |c: &Conversion| c.segments.iter().filter(|s| s.kind.is_word_lang()).count();
        // The whole word, spaced or not from what is before it: "what", "ok".
        let whole = now.segments.last().is_some_and(|s| s.text == word) && engine.is_english(word);
        // One key completes one word at most: 足 + t is no "a shit".
        let splits = words(&now) > words(&before) + 1;
        let accept = whole || !splits && match now.segments.last() {
            // Any English instead of kana that are no word: ングイェ + n is nguyen.
            Some(last) if matches!(last.kind, Kind::En | Kind::Lit) => {
                before.segments.last().is_some_and(|s| s.kind == Kind::Kana) || (last.text.len() >= 3 && engine.is_common_english(&last.text))
            }
            Some(last) if last.kind == Kind::Vi => true,
            _ => waiting == "n" && words(&now) <= words(&before),
        };
        if accept { all } else { end }
    }

    /// The keys whose conversion is on the screen; any others are shown as typed.
    fn shown(&self, engine: &Engine) -> &str {
        &self.keys[..self.settled(engine, &self.keys)]
    }

    fn convert(&self, engine: &Engine, keys: &str) -> Arc<Conversion> {
        let mut recent = self.recent.borrow_mut();
        if let Some((_, conv)) = recent.iter().find(|(k, _)| k == keys) {
            return conv.clone();
        }
        let conv = Arc::new(engine.convert_text(keys));
        if recent.len() == REMEMBERED {
            recent.remove(0);
        }
        recent.push((keys.to_string(), conv.clone()));
        conv
    }

    /// Settle the text of `keys[..at]`. `conv` is the conversion on the screen.
    fn fix(&mut self, conv: &Conversion, at: usize) {
        if at > self.fixed {
            let gone = text_offset(conv, &self.keys[..at]) - text_offset(conv, &self.keys[..self.fixed]);
            self.screen.drain(..gone);
            self.fixed = at;
        }
    }

    /// Let go of the oldest keys once there are too many. Their text stays.
    fn shorten(&mut self, engine: &Engine) {
        if self.keys.len() <= MAX_KEYS || self.held {
            return;
        }
        let conv = self.convert(engine, self.shown(engine));
        let len = self.keys.len();
        let oldest = &self.keys[..len - KEEP_KEYS];
        let space = oldest.rfind(' ').filter(|space| len - space < MAX_KEYS - 10);
        let (drop, fixed) = if let Some(space) = space {
            // One word stays as context: the space after it depends on both sides.
            (oldest[..space].rfind(' ').map_or(0, |i| i + 1), space)
        } else {
            // Japanese typed as one stream: between two words, best after a mark.
            let at = |mark: bool| {
                let ends = conv.segments.iter().filter(|s| !mark || s.kind == Kind::Sym).map(|s| key_offset(&self.keys, s.end));
                ends.take_while(|&end| end <= oldest.len()).last()
            };
            let Some(cut) = at(true).or_else(|| at(false)) else {
                return self.end(); // nothing here can be read as words
            };
            let spaces = self.keys[cut..].bytes().take_while(|&b| b == b' ').count();
            (cut + spaces, cut + spaces)
        };
        self.fix(&conv, fixed);
        if drop == self.fixed && self.screen.starts_with(' ') {
            self.screen.remove(0);
        }
        let drop = drop.min(self.fixed);
        self.keys.drain(..drop);
        self.fixed -= drop;
    }

    /// Backspace takes away the last character on the screen, and the keys that
    /// made it. A kanji can't lose just its last character's keys, so its reading
    /// gets shorter by one kana instead (明日 -> あし -> 足).
    fn backspace(&mut self, engine: &Engine) -> Outcome {
        self.switched = false;
        let mut target = self.screen.clone();
        if target.pop().is_none() {
            return self.leave();
        }
        if target.is_empty() && self.fixed == 0 {
            return self.leave();
        }
        let open = self.keys.len() - self.fixed;
        let shorter = (1..=open.min(LAST_CHAR_KEYS)).map(|n| self.keys[..self.keys.len() - n].to_string());
        // Vietnamese: "tieengs" loses the g, not the tone key typed after it.
        let token = self.keys.rfind(' ').map_or(0, |i| i + 1).max(self.fixed);
        let without = (token..self.keys.len()).rev().map(|i| format!("{}{}", &self.keys[..i], &self.keys[i + 1..]));
        let without = without.take(if engine.word_lang == WordLang::Vietnamese { 12 } else { 0 });
        let found = shorter.chain(without).find(|keys| self.render(engine, keys) == target);
        if let Some(keys) = found {
            self.keys = keys;
            self.screen = target;
            return Outcome::PassThrough;
        }
        let kana = last_kana(&self.keys[self.fixed..]);
        self.keys.truncate(self.keys.len() - kana);
        let outcome = self.update(engine, None);
        if self.keys.is_empty() {
            self.end();
        }
        outcome
    }

    /// A key while the list is open; `None` closes it.
    fn list_key(&mut self, engine: &mut Engine, key: Key) -> Option<Outcome> {
        let list = self.list.as_mut()?;
        let n = list.items.len();
        let word = list.word;
        match key {
            Key::Up => list.selected = (list.selected + n - 1) % n,
            Key::Down | Key::Tab => list.selected = (list.selected + 1) % n,
            Key::Char(c @ '1'..='9') => {
                let i = c as usize - '1' as usize;
                return Some(if i < n { self.pick(engine, i) } else { Outcome::Handled });
            }
            Key::Enter => {
                let i = list.selected;
                return Some(self.pick(engine, i));
            }
            Key::Escape => self.list = None,
            Key::Left => self.show_choices(engine, |i| i < word, true),
            Key::Right => self.show_choices(engine, |i| i > word, false),
            _ => return None,
        }
        Some(Outcome::Handled)
    }

    /// Open the list for the last Japanese word. False without one: Tab is then
    /// the app's, as in plain English or Vietnamese text.
    fn open_list(&mut self, engine: &Engine) -> bool {
        if self.held {
            return false;
        }
        self.show_choices(engine, |_| true, true);
        self.list.is_some()
    }

    /// Show the choices for the last (or first) word that has some, among those
    /// `wanted`. Without one the list stays as it is.
    fn show_choices(&mut self, engine: &Engine, wanted: impl Fn(usize) -> bool, last: bool) {
        let conv = engine.convert(self.shown(engine), true);
        let from = key_count(&self.keys[..self.fixed]);
        let moving = self.list.is_some();
        let mut found = conv.segments.iter().enumerate().filter_map(|(i, seg)| {
            let japanese = matches!(seg.kind, Kind::Ja | Kind::Kana);
            if !wanted(i) || seg.start < from || !(japanese || moving && seg.kind.is_word_lang()) {
                return None;
            }
            let items = choices(seg);
            (items.len() > 1).then_some(List { items, selected: 1, word: i })
        });
        if let Some(list) = if last { found.last() } else { found.next() } {
            self.list = Some(list);
        }
    }

    fn pick(&mut self, engine: &mut Engine, i: usize) -> Outcome {
        let Some(list) = self.list.take() else { return Outcome::Handled };
        let conv = self.convert(engine, self.shown(engine));
        match (conv.segments.get(list.word), list.items.get(i)) {
            (Some(seg), Some(item)) if *item != seg.text => self.teach(engine, seg.start, seg.end, item),
            _ => Outcome::Handled,
        }
    }

    /// Shift+Space: the last word in the other language. `None` if it has none.
    fn switch_language(&mut self, engine: &mut Engine) -> Option<Outcome> {
        if self.held {
            return None;
        }
        let conv = engine.convert(&self.keys, true);
        let from = key_count(&self.keys[..self.fixed]);
        let seg = conv.segments.iter().rev().find(|s| s.kind != Kind::Sym).filter(|s| s.start >= from)?;
        let other = seg.flip.clone()?;
        let waiting = self.settled(engine, &self.keys) < self.keys.len();
        self.switched = true;
        if waiting && matches!(seg.kind, Kind::Ja | Kind::Kana) {
            // Shown as typed so far, so this is the other language already.
            return Some(self.update(engine, None));
        }
        Some(self.teach(engine, seg.start, seg.end, &other))
    }

    fn teach(&mut self, engine: &mut Engine, start: usize, end: usize, text: &str) -> Outcome {
        let keys = self.shown(engine).to_string();
        engine.learn(&keys, start, end, text);
        self.recent.borrow_mut().clear();
        self.learned = true;
        self.update(engine, None)
    }
}

/// What the list offers for a word, starting with the word itself. After an
/// English word comes its Japanese reading, the likely alternative; a Japanese
/// word has other kanji first and the English version last.
fn choices(seg: &jpkcore::Segment) -> Vec<String> {
    let mut items = vec![seg.text.clone()];
    let flip = seg.flip.clone().filter(|f| *f != seg.text);
    let flip_first = seg.kind.is_word_lang();
    if flip_first {
        items.extend(flip.clone());
    }
    let room = MAX_ITEMS - (!flip_first && flip.is_some()) as usize;
    for c in &seg.candidates {
        if items.len() < room && !items.contains(c) && Some(c) != flip.as_ref() && jpkcore::erasable(c) {
            items.push(c.clone());
        }
    }
    if !flip_first {
        items.extend(flip);
    }
    items
}

/// Segment positions count the typed characters without spaces.
fn key_count(keys: &str) -> usize {
    keys.bytes().filter(|&b| b != b' ').count()
}

/// The byte offset in `keys` right after its first `count` characters.
fn key_offset(keys: &str, count: usize) -> usize {
    keys.bytes().enumerate().filter(|&(_, b)| b != b' ').nth(count.saturating_sub(1)).map_or(0, |(i, _)| i + 1)
}

/// Where the text of the keys after `left` starts in `conv.text`, with the
/// space before it if there is one.
fn text_offset(conv: &Conversion, left: &str) -> usize {
    let at = key_count(left);
    if at == 0 {
        return 0;
    }
    let mut pos = 0;
    for seg in &conv.segments {
        if seg.start >= at {
            return pos;
        }
        pos += conv.text[pos..].starts_with(' ') as usize + seg.text.len();
    }
    conv.text.len()
}

/// How many keys at the end of `keys` type its last kana (or character).
fn last_kana(keys: &str) -> usize {
    const TWO: &[&str] = &[
        "sh", "ch", "ts", "ky", "gy", "sy", "zy", "jy", "ty", "cy", "dy", "ny", "hy", "fy", "by", "py", "my", "ry", "th", "dh", "tw", "dw",
        "xy", "xt",
    ];
    let b = keys.as_bytes();
    let n = b.len();
    if n < 2 || !matches!(b[n - 1], b'a' | b'i' | b'u' | b'e' | b'o') || !b[n - 2].is_ascii_alphabetic() {
        return n.min(1);
    }
    if matches!(b[n - 2], b'a' | b'i' | b'u' | b'e' | b'o') {
        return 1;
    }
    if n >= 3 && TWO.contains(&&keys[n - 3..n - 1]) {
        return 3;
    }
    2
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Tests need the real engine data; they are skipped when it is missing.
    fn load(lang: WordLang) -> Option<Engine> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../mixed/data");
        jpkcore::loader::load_engine_pair(&dir, lang).ok()
    }

    /// An app with a text field, typed into through the composer.
    struct App {
        engine: Engine,
        composer: Composer,
        text: String,
        /// Most characters one key took back.
        most_erased: usize,
    }

    impl App {
        fn new(lang: WordLang) -> Option<App> {
            Some(App { engine: load(lang)?, composer: Composer::new(), text: String::new(), most_erased: 0 })
        }

        fn apply(&mut self, key: Option<Key>, outcome: &Outcome) {
            match outcome {
                Outcome::Handled => {}
                Outcome::Edit { backspaces, text } => {
                    self.most_erased = self.most_erased.max(*backspaces);
                    for _ in 0..*backspaces {
                        assert!(self.text.pop().is_some(), "erased text that was there before");
                    }
                    self.text += text;
                }
                Outcome::PassThrough => match key {
                    Some(Key::Char(c)) => self.text.push(c),
                    Some(Key::Space | Key::ShiftSpace) => self.text.push(' '),
                    Some(Key::Backspace) => {
                        self.text.pop();
                    }
                    Some(Key::Enter) => self.text.push('\n'),
                    _ => {}
                },
            }
            assert!(self.text.ends_with(&self.composer.screen), "the app shows {:?}, not {:?}", self.text, self.composer.screen);
        }

        fn key(&mut self, key: Key) -> Outcome {
            let outcome = self.composer.key(&mut self.engine, key);
            self.apply(Some(key), &outcome);
            outcome
        }

        fn typ(&mut self, keys: &str) -> &str {
            for c in keys.chars() {
                self.key(if c == ' ' { Key::Space } else { Key::Char(c) });
            }
            &self.text
        }

        /// Type into an empty field and press Enter.
        fn line(&mut self, keys: &str) -> String {
            self.composer.end();
            self.text.clear();
            self.typ(keys);
            assert_eq!(self.key(Key::Enter), Outcome::PassThrough, "Enter is always the app's");
            assert!(!self.composer.is_composing());
            self.text.trim_end_matches('\n').to_string()
        }
    }

    fn en() -> Option<App> {
        App::new(WordLang::English)
    }

    fn vi() -> Option<App> {
        App::new(WordLang::Vietnamese)
    }

    #[test]
    fn text_is_in_the_app_before_enter() {
        let Some(mut app) = en() else { return };
        app.text = "already here ".into();
        assert_eq!(app.typ("ashitanomeetingha10jikaradesu."), "already here 明日のmeetingは10時からです。");
        assert_eq!(app.key(Key::Enter), Outcome::PassThrough);
        // Nothing composed: every key is the app's.
        for k in [Key::Enter, Key::Space, Key::ShiftSpace, Key::Backspace, Key::Tab, Key::Left, Key::Escape] {
            assert_eq!(app.composer.key(&mut app.engine, k), Outcome::PassThrough);
        }
    }

    #[test]
    fn english_is_left_alone() {
        let Some(mut app) = en() else { return };
        for text in [
            "Linh Nguyen",
            "nguyen",
            "He said no to the new one.",
            "Can you review my PR? Thanks!",
            "I don't think we're ready at ten o'clock, he's late.",
            "the roadmap, a codename and some localization",
            "the strap - with one hand, a late-night call",
            "Can you send me the notes, so we can demo it to the client?",
            "see (the \"new\" one) at example.com/a?b=1",
        ] {
            assert_eq!(app.line(text), text);
        }
    }

    /// The last word gets no space or Enter first, so it must be right without
    /// one: おk, うぁt and フォr used to stay behind.
    #[test]
    fn the_last_word_needs_no_space() {
        let words = "ok it if up at what for your was with just get about well will want would should first find \
                     work wait night years hear show meeting today";
        let Some(mut app) = en() else { return };
        // (Some are Telex in the Vietnamese pair: of = ò, as in English + Vietnamese.)
        for word in words.split_whitespace().chain(["of", "is", "us", "or", "as"]) {
            assert_eq!(app.line(word), word);
        }
        let Some(mut app) = vi() else { return };
        for word in words.split_whitespace().filter(|w| !jpkcore::viet::decode(w).is_some_and(|s| s.marked)) {
            assert_eq!(app.line(word), word);
        }
    }

    /// English is typed like in any other app: hardly a key corrects anything.
    #[test]
    fn typing_english_does_not_flicker() {
        let Some(mut app) = en() else { return };
        app.typ("Hi ");
        let mut edits = 0;
        for c in "Can you send me the notes, so we can demo it to the client? He said no to the new one.".chars() {
            let key = if c == ' ' { Key::Space } else { Key::Char(c) };
            edits += matches!(app.key(key), Outcome::Edit { .. }) as usize;
        }
        assert!(edits <= 4, "{edits} corrections: {}", app.text);
        assert!(app.most_erased <= 7, "{}", app.most_erased);
    }

    /// An English sentence with a Japanese term keeps its spaces and English
    /// punctuation; a Japanese one with English words is written as Japanese.
    #[test]
    fn the_grammar_decides_spaces_and_punctuation() {
        let Some(mut app) = en() else { return };
        assert_eq!(app.line("The train into shinjukueki was full, as usual."), "The train into 新宿駅 was full, as usual.");
        assert_eq!(app.line("konoissuehaashitamadenifixshimasu. Thanks!"), "このissueは明日までにfixします。Thanks!");
        assert_eq!(app.line("kyou, sono idea ha totemo ii desu."), "今日、そのideaはとてもいいです。");
        let Some(mut app) = vi() else { return };
        assert_eq!(app.line("Hoom nay tooi cos kaigi lucs 3 giowf."), "Hôm nay tôi có 会議 lúc 3 giờ.");
        assert_eq!(app.line("kanojo ha, mori no naka wo arui ta."), "彼女は、森の中を歩いた。");
    }

    #[test]
    fn vietnamese_beside_japanese() {
        let Some(mut app) = vi() else { return };
        for (keys, want) in [
            ("To6i d9i ve62 nha2", "Tôi đi về nhà"),
            ("toi khong biet no o dau", "toi khong biet no o dau"),
            // One-word messages; alone these used to become だ, お, の.
            ("da", "da"),
            ("no", "no"),
            ("se.", "se."),
            ("desu", "です"),
            // mori, sora read as Telex mỏi, sỏa; between Japanese words they
            // must stay Japanese.
            ("kanojo ha sora wo miage ta.", "彼女は空を見上げた。"),
            ("nuts 'Luwu thay ddooir' dichj", "nút 'Lưu thay đổi' dịch"),
            ("luoon nhes.\"*", "luôn nhé.\"*"),
            ("daily stand-up", "daily stand-up"),
            ("ra-men", "ラーメン"),
            ("sora,mori", "空、森"),
            ("toi sua engine", "toi sua engine"),
            ("Nguyen", "Nguyen"),
            ("tooi nghix", "tôi nghĩ"),
            ("kimono", "着物"),
            // English words whose marks no Vietnamese word has.
            ("Google Meet", "Google Meet"),
        ] {
            assert_eq!(app.line(keys), want, "{keys}");
        }
    }

    /// The same Telex keys must give the same word in every pair.
    #[test]
    fn telex_matches_english_vietnamese() {
        use novakey_core::{EngineResult, KeyClass, TelexEngine};
        let sentences = include_str!("../../mixed/tests/vi/telex.tsv");
        let extra = "hoaf hoas khoas khoer oaf thoar toaf thuowr thuyr muaf quyeen giuwowngf hoawcj ddieeuf";
        let mut checked = 0;
        for word in sentences.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split('\t').next()).chain([extra]).flat_map(|l| l.split(' ')) {
            let word = word.trim_end_matches(['.', ',', '?', '!']);
            let Some(ours) = jpkcore::viet::decode(word).filter(|s| s.marked) else { continue };
            let mut telex = TelexEngine::new();
            let mut shown = String::new();
            for c in word.chars() {
                match telex.process_key(KeyClass::Letter(c.to_ascii_lowercase()), c.is_ascii_uppercase(), false, false) {
                    EngineResult::Replace { backspaces, text } | EngineResult::Restore { backspaces, text } => {
                        (0..backspaces).for_each(|_| {
                            shown.pop();
                        });
                        shown += &text;
                    }
                    _ => shown.push(c),
                }
            }
            assert_eq!(ours.text, shown, "{word}");
            checked += 1;
        }
        assert!(checked > 1000, "{checked}");
    }

    /// 明日 on the way: ashit is not two English words.
    #[test]
    fn an_unfinished_word_is_not_split_into_english_words() {
        let Some(mut app) = en() else { return };
        for (keys, want) in [("ashit", "足t"), ("ashita", "明日"), ("kyouhaashit", "今日は足t"), ("kinounobug", "昨日のbug")] {
            app.line("");
            app.text.clear();
            assert_eq!(app.typ(keys), want, "{keys}");
        }
    }

    #[test]
    fn backspace_takes_the_last_character() {
        let Some(mut app) = en() else { return };
        app.typ("ashitaha");
        assert_eq!(app.key(Key::Backspace), Outcome::PassThrough);
        assert_eq!(app.text, "明日");
        assert_eq!(app.typ("no"), "明日の");
        app.line("");
        app.text.clear();
        app.typ("please review it");
        for _ in 0..3 {
            assert_eq!(app.key(Key::Backspace), Outcome::PassThrough);
        }
        assert_eq!(app.typ("s"), "please reviews");
        // Down to nothing, and one more for the text before.
        app.line("");
        app.text = "x".into();
        app.typ("kyouha");
        for _ in 0..20 {
            app.key(Key::Backspace);
        }
        assert!(app.text.is_empty() && !app.composer.is_composing());

        let Some(mut app) = vi() else { return };
        app.typ("tieengs");
        assert_eq!(app.text, "tiếng");
        assert_eq!(app.key(Key::Backspace), Outcome::PassThrough);
        assert_eq!(app.text, "tiến");
        assert_eq!(app.typ("g Vieejt"), "tiếng Việt");
    }

    #[test]
    fn choices_change_the_word_in_place() {
        let Some(mut app) = en() else { return };
        app.typ("kinou");
        let before = app.text.clone();
        assert_eq!(app.key(Key::Tab), Outcome::Handled);
        let list = app.composer.list().unwrap().clone();
        assert_eq!(list.items[0], before);
        assert_eq!(list.items.last().map(String::as_str), Some("kinou"), "the English version comes last");
        app.key(Key::Enter); // picks; the app must not get it
        assert_eq!(app.text, list.items[1]);
        assert!(app.composer.take_learned() && app.composer.list().is_none());
        assert_eq!(app.line("kinou"), list.items[1], "learned");
    }

    #[test]
    fn arrows_move_the_list_to_another_word() {
        let Some(mut app) = en() else { return };
        app.typ("kinounobugwofixshita");
        app.key(Key::Tab);
        let last = app.composer.list().unwrap().items[0].clone();
        for _ in 0..10 {
            app.key(Key::Left);
        }
        assert_eq!(app.composer.list().unwrap().items[0], "昨日");
        app.key(Key::Char('2'));
        assert!(!app.text.starts_with("昨日") && app.text.ends_with(&last), "{}", app.text);
        app.key(Key::Tab);
        app.key(Key::Escape);
        assert!(app.composer.list().is_none() && app.composer.is_composing());
        // Without a list the arrows move the cursor: composing is over.
        assert_eq!(app.key(Key::Left), Outcome::PassThrough);
        assert!(!app.composer.is_composing());
    }

    #[test]
    fn tab_is_the_apps_without_japanese() {
        for app in [en(), vi()] {
            let Some(mut app) = app else { return };
            app.typ("linh nguyen");
            assert_eq!(app.key(Key::Tab), Outcome::PassThrough);
            assert!(!app.composer.is_composing());
        }
    }

    #[test]
    fn shift_space_switches_the_last_word() {
        let Some(mut app) = en() else { return };
        app.typ("kinou");
        app.key(Key::ShiftSpace);
        assert_eq!(app.text, "kinou");
        app.key(Key::ShiftSpace);
        assert_ne!(app.text, "kinou");
        assert!(app.composer.take_learned());
        // A word with no other reading: Shift was still held from the capitals.
        app.line("");
        app.text.clear();
        app.typ("NASA");
        app.key(Key::ShiftSpace);
        assert_eq!(app.text, "NASA ");
    }

    #[test]
    fn letters_wait_for_the_password_check() {
        let Some(mut app) = en() else { return };
        app.composer.hold();
        assert_eq!(app.typ("ashita"), "ashita");
        assert_eq!(app.key(Key::Backspace), Outcome::PassThrough);
        app.typ("a");
        let outcome = app.composer.release(&app.engine);
        app.apply(None, &outcome);
        assert_eq!(app.typ("ha"), "明日は");
        // Entered before the answer: it stays as typed.
        app.line("");
        app.text.clear();
        app.composer.hold();
        app.typ("ashita");
        app.key(Key::Enter);
        assert_eq!(app.text, "ashita\n");
        assert_eq!(app.composer.release(&app.engine), Outcome::Handled);
    }

    /// Editors close brackets and quotes themselves, so an opening one is never
    /// erased and typed again.
    #[test]
    fn brackets_are_never_typed_again() {
        let Some(mut app) = en() else { return };
        for c in "kono (ashita no meeting ha \"tanoshii\" desu) wo shimasu.".chars() {
            let key = if c == ' ' { Key::Space } else { Key::Char(c) };
            let old = app.text.clone();
            if let Outcome::Edit { backspaces, text } = app.key(key) {
                let kept = old.chars().count() - backspaces;
                assert!(!old.chars().skip(kept).any(|c| "()\"".contains(c)), "erased {old:?} -> {text:?}");
            }
        }
        assert_eq!(app.text, "この(明日のmeetingは\"楽しい\"です)をします。");
    }

    #[test]
    fn long_text_keeps_words_and_spaces() {
        let en_text = "Please review the project platform - the late-night escalators near the station today";
        let vi_keys = "Hoom nay tooi ddi lamf vieecj cungf vowis anh em trong coong ty vaf uoongs caf phee suwax ddas";
        let vi_text = "Hôm nay tôi đi làm việc cùng với anh em trong công ty và uống cà phê sữa đá";
        // Shift the cut across a word, letter by letter.
        for pad in (1..12).step_by(3) {
            let x = "1".repeat(pad);
            if let Some(mut app) = en() {
                let text = format!("{x} {en_text} {en_text} {en_text}");
                assert_eq!(app.line(&text), text);
            }
            if let Some(mut app) = vi() {
                assert_eq!(app.line(&format!("{x} {vi_keys} {vi_keys}")), format!("{x} {vi_text} {vi_text}"));
            }
        }
    }

    #[test]
    fn long_japanese_without_spaces_is_cut_between_words() {
        let Some(mut app) = en() else { return };
        app.line(&"ashitanomeetingha10jikaradesu.".repeat(8));
        assert_eq!(app.text.trim_end(), "明日のmeetingは10時からです。".repeat(8));
        assert!(app.most_erased < 20, "{}", app.most_erased);
        let one = "ashitahatomodachitotoukyoueigawomini".repeat(6);
        app.line(&one);
        assert!(!app.text.contains("tomo"), "{}", app.text);
        app.line(&"q".repeat(400));
        assert_eq!(app.text.trim_end(), "q".repeat(400));
    }
}
