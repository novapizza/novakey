//! What the English + Korean and Vietnamese + Korean pairs do with each key.
//!
//! As in the Japanese pairs, letters go straight into the app and are corrected
//! with backspaces, and what the app shows is what stays. It is simpler here:
//! spaces and marks stay as typed, and the same keys always give the same
//! Hangul, so the only correction is between the languages.

use jpkcore::ko::{self, hangul, Korean, Reading, Run};

use crate::{Key, Outcome};

/// The composer looks at this many keys, and keeps this many when it lets go.
const MAX_KEYS: usize = 100;
const KEEP_KEYS: usize = 50;
/// Words further back than this are settled.
const OPEN_WORDS: usize = 3;

#[derive(Default)]
pub struct KoreanComposer {
    /// The keys behind the text being composed.
    keys: String,
    /// What the app shows for them.
    screen: String,
    /// Words, by where they start in `keys`, that are not decided again.
    locks: Vec<(usize, Reading)>,
    /// The last of `locks` holds only until the word goes on: Backspace must not
    /// change the language of what is left.
    paused: bool,
    /// The last syllable is finished, so Backspace takes all of it and not only
    /// its last letter.
    finished: bool,
    /// Letters stay as typed until `release` (see `Composer::hold`).
    held: bool,
    learned: bool,
}

impl KoreanComposer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_composing(&self) -> bool {
        !self.keys.is_empty()
    }

    /// True once after a switch by hand taught the engine something.
    pub fn take_learned(&mut self) -> bool {
        std::mem::take(&mut self.learned)
    }

    /// Forget the text being composed. It stays in the app as it is.
    pub fn end(&mut self) {
        *self = KoreanComposer { learned: self.learned, ..Default::default() };
    }

    pub fn hold(&mut self) {
        self.held = true;
    }

    pub fn allow(&mut self) {
        self.held = false;
    }

    pub fn release(&mut self, engine: &Korean) -> Outcome {
        if !std::mem::take(&mut self.held) || !self.is_composing() {
            return Outcome::Handled;
        }
        self.update(engine, None)
    }

    pub fn key(&mut self, engine: &mut Korean, key: Key) -> Outcome {
        match key {
            Key::Char(c) if c.is_ascii_graphic() => self.typed(engine, c),
            _ if !self.is_composing() => Outcome::PassThrough,
            Key::Space => self.typed(engine, ' '),
            Key::ShiftSpace => match self.switch_language(engine) {
                Some(outcome) => outcome,
                None => self.typed(engine, ' '),
            },
            Key::Backspace => self.backspace(engine),
            _ => {
                self.end();
                Outcome::PassThrough
            }
        }
    }

    // ---- internals ----

    fn lock(&mut self, start: usize, reading: Reading) {
        self.locks.retain(|l| l.0 != start);
        self.locks.push((start, reading));
    }

    fn typed(&mut self, engine: &Korean, c: char) -> Outcome {
        if c.is_ascii_alphabetic() && self.keys.ends_with(|c: char| c.is_ascii_alphabetic()) {
            // The word goes on. Korean chosen by hand stays Korean.
            let start = ko::runs(&self.keys).last().map_or(0, |r| r.0);
            let paused = std::mem::take(&mut self.paused);
            self.locks.retain(|l| l.0 != start || !paused && matches!(l.1, Reading::Korean | Reading::Ending(_) | Reading::VietnameseEnding(_)));
        }
        self.paused = false;
        self.finished = !c.is_ascii_alphabetic();
        self.keys.push(c);
        let outcome = self.update(engine, Some(c));
        if !self.held {
            // Editors add the closing one by themselves. Typing an opening one
            // again would add another, so nothing before it may change any more.
            let mark = matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '`' | '\'');
            if mark || c == ' ' {
                self.settle(engine, if mark { 0 } else { OPEN_WORDS });
            }
            self.shorten(engine);
        }
        outcome
    }

    /// Decide all words but the last `open`.
    fn settle(&mut self, engine: &Korean, open: usize) {
        let runs = engine.convert(&self.keys, &self.locks);
        for run in &runs[..runs.len().saturating_sub(open)] {
            self.lock(run.start, run.reading);
        }
    }

    /// Let go of the oldest keys once there are too many. Their text stays.
    fn shorten(&mut self, engine: &Korean) {
        if self.keys.len() <= MAX_KEYS {
            return;
        }
        let Some(space) = self.keys[..self.keys.len() - KEEP_KEYS].rfind(' ') else {
            return self.end(); // no text looks like this
        };
        let runs = engine.convert(&self.keys, &self.locks);
        let open = runs.last().filter(|r| r.end == self.keys.len() && self.locks.iter().all(|l| l.0 != r.start)).map(|r| r.start - space - 1);
        // What stays is read as it was, though its beginning is gone.
        self.locks = runs.iter().filter(|r| r.start > space).map(|r| (r.start - space - 1, r.reading)).collect();
        self.keys.drain(..=space);
        self.screen = self.render(engine);
        // Only now: without the words before it, it could be read differently.
        self.locks.retain(|l| Some(l.0) != open);
    }

    fn render(&self, engine: &Korean) -> String {
        if self.held {
            return self.keys.clone();
        }
        ko::line(&self.keys, &engine.convert(&self.keys, &self.locks))
    }

    /// Make the app show what the keys mean now. `typed` is the character the
    /// pressed key would insert by itself.
    fn update(&mut self, engine: &Korean, typed: Option<char>) -> Outcome {
        let new = self.render(engine);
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

    /// The word the caret is right after, if any.
    fn last_run(&self, engine: &Korean) -> Option<Run> {
        engine.convert(&self.keys, &self.locks).pop().filter(|r| r.end == self.keys.len())
    }

    /// In a syllable still being typed, Backspace takes the last letter: 한 -> 하.
    /// Anywhere else it takes a character, as in any app.
    fn backspace(&mut self, engine: &Korean) -> Outcome {
        let run = if self.held { None } else { self.last_run(engine) };
        if let Some(run) = run.as_ref().filter(|r| r.reading == Reading::Vietnamese) {
            return self.backspace_vietnamese(engine, run.start);
        }
        let mut gone = 1;
        if let Some(run) = &run {
            let keys = &self.keys[run.start..];
            let mut reading = run.reading;
            let hangul_from = match reading {
                Reading::Korean => Some(0),
                Reading::Ending(at) | Reading::VietnameseEnding(at) => Some(at),
                _ => None,
            };
            if let Some(from) = hangul_from {
                if let Some(unit) = hangul::read(&keys[from..]).last() {
                    let n = unit.end - unit.start;
                    if self.finished || n == 1 {
                        gone = n;
                        self.finished = true;
                    }
                }
            }
            let left = keys.len() - gone;
            reading = match reading {
                Reading::Ending(at) if left <= at => Reading::English,
                Reading::VietnameseEnding(at) if left <= at => Reading::Vietnamese,
                Reading::Starting(at) if left <= at => Reading::Korean,
                r => r,
            };
            self.locks.retain(|l| l.0 != run.start);
            if left > 0 {
                self.lock(run.start, reading);
                self.paused = true;
            }
        }
        self.keys.truncate(self.keys.len() - gone);
        if run.is_none() && !self.held {
            // Back at the end of a word: it stays as the app shows it.
            let before = format!("{} ", self.keys);
            let last = engine.convert(&before, &self.locks).pop().filter(|r| r.end == self.keys.len());
            if let Some(last) = last {
                if !self.locks.iter().any(|l| l.0 == last.start) {
                    self.lock(last.start, last.reading);
                    self.paused = true;
                }
                self.finished = true;
            }
        }
        self.erased(engine)
    }

    /// The keys are those left after Backspace. Mostly the app only has to take a
    /// character, but the words before can now read differently too.
    fn erased(&mut self, engine: &Korean) -> Outcome {
        let mut one_less = self.screen.clone();
        let outcome = self.update(engine, None);
        one_less.pop();
        let plain = self.screen == one_less;
        if self.keys.is_empty() {
            self.end();
        }
        if plain { Outcome::PassThrough } else { outcome }
    }

    /// A Vietnamese letter can be several keys, and the tone comes after others:
    /// tiếng is tieengs, and without its last letter tieens.
    fn backspace_vietnamese(&mut self, engine: &Korean, start: usize) -> Outcome {
        let Some(left) = engine.telex.as_ref().and_then(|t| t.without_last(&self.keys[start..])) else {
            self.end(); // the app takes the letter, and what is left stays
            return Outcome::PassThrough;
        };
        self.keys.truncate(start);
        self.keys += &left;
        self.locks.retain(|l| l.0 != start);
        if !left.is_empty() {
            self.lock(start, Reading::Vietnamese);
            self.paused = true;
        }
        self.erased(engine)
    }

    /// Shift+Space: the last word in the other language, now and from now on.
    /// `None` if there is no word.
    fn switch_language(&mut self, engine: &mut Korean) -> Option<Outcome> {
        if self.held {
            return None;
        }
        let run = engine.convert(&self.keys, &self.locks).pop()?;
        // Shift was still held from the capitals: "PR " is no request to switch.
        if matches!(run.reading, Reading::English | Reading::Vietnamese) && self.keys[..run.end].ends_with(|c: char| c.is_ascii_uppercase()) {
            return None;
        }
        let reading = engine.other(&self.keys, &run);
        engine.learn(&self.keys[run.start..run.end], reading);
        self.learned = true;
        self.lock(run.start, reading);
        self.paused = false;
        self.finished = true;
        Some(self.update(engine, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// `None` without the model (`jpk train-ko`).
    fn engine() -> Option<Korean> {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../mixed/data");
        if !data.join(ko::MODEL_FILE).is_file() {
            eprintln!("skipped: no {}", ko::MODEL_FILE);
            return None;
        }
        Some(Korean::load(&data).unwrap())
    }

    struct App {
        engine: Korean,
        composer: KoreanComposer,
        text: String,
    }

    impl App {
        fn new() -> Option<App> {
            Some(App { engine: engine()?, composer: KoreanComposer::new(), text: String::new() })
        }

        fn vietnamese() -> Option<App> {
            engine()?;
            let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../mixed/data");
            let engine = Korean::load_with_vietnamese(&data, &data.join("vi")).unwrap();
            Some(App { engine, composer: KoreanComposer::new(), text: String::new() })
        }

        fn key(&mut self, key: Key) {
            match self.composer.key(&mut self.engine, key) {
                Outcome::PassThrough => match key {
                    Key::Char(c) => self.text.push(c),
                    Key::Space | Key::ShiftSpace => self.text.push(' '),
                    Key::Enter => self.text.push('\n'),
                    Key::Backspace => {
                        self.text.pop();
                    }
                    _ => {}
                },
                outcome => self.apply(outcome),
            }
        }

        fn apply(&mut self, outcome: Outcome) {
            if let Outcome::Edit { backspaces, text } = outcome {
                (0..backspaces).for_each(|_| assert!(self.text.pop().is_some()));
                self.text += &text;
            }
        }

        /// `<` Backspace, `~` Shift+Space, `|` Enter.
        fn typed(&mut self, keys: &str) -> &str {
            for c in keys.chars() {
                self.key(match c {
                    ' ' => Key::Space,
                    '<' => Key::Backspace,
                    '~' => Key::ShiftSpace,
                    '|' => Key::Enter,
                    c => Key::Char(c),
                });
            }
            &self.text
        }
    }

    fn check(cases: &[(&str, &str)]) {
        check_in(App::new, cases)
    }

    fn check_in(start: fn() -> Option<App>, cases: &[(&str, &str)]) {
        for (keys, want) in cases {
            let Some(mut app) = start() else { return };
            assert_eq!(app.typed(keys), *want, "{keys}");
        }
    }

    #[test]
    fn types_both_languages() {
        check(&[
            ("dkssudgktpdy", "안녕하세요"),
            ("dhsmf meetingdptj qhkdy.", "오늘 meeting에서 봐요."),
            ("PRdmf dhffuTdjdy", "PR을 올렸어요"),
            ("let me know when you are done", "let me know when you are done"),
            ("rkatkgkqslek zzz|", "감사합니다 ㅋㅋㅋ\n"),
            ("it's so good, don't", "it's so good, don't"),
            ("PR ", "PR "),
            ("co-founder ", "co-founder "),
            ("Mapo-gu, ", "Mapo-gu, "),
            ("follow-updmf ", "follow-up을 "),
            ("dnjf-rma ghldml", "월-금 회의"),
            ("so-to ckrk ", "내-새 차가 "),
            ("A2 Asms", "A2 A는"),
            ("so to ckrk ", "내 새 차가 "),
        ]);
    }

    #[test]
    fn backspace_takes_letters_then_syllables() {
        check(&[
            ("dkssud<", "안녀"),
            ("dkssud<<<", "안"),
            ("dkssud<<<<", ""),
            ("dkssud <", "안녕"),
            ("dkssud <<", "안"),
            ("dkssud <<sud", "안녕"),
            ("meetingdptj<<<<", "meeting"),
            ("meetingdptj<<<<<", "meetin"),
            ("hello<<", "hel"),
            ("ekfr<l", "다리"),
        ]);
    }

    #[test]
    fn types_vietnamese_and_korean() {
        check_in(App::vietnamese, &[
            ("tieengs Vieejt ", "tiếng Việt "),
            ("anh owi, dkssudgktpdy", "anh ơi, 안녕하세요"),
            ("Haf Nooijdptj ", "Hà Nội에서 "),
            ("meetingdptj nois ", "meeting에서 nói "),
            ("we still use some of the same names", "we still use some of the same names"),
            ("nguwowif nguoiwf ddi", "người người đi"),
            ("PR ", "PR "),
            ("iff ", "if "),
        ]);
    }

    #[test]
    fn backspace_takes_vietnamese_letters() {
        check_in(App::vietnamese, &[
            ("tieengs<", "tiến"),
            ("tieengs<<<eengs ", "tiếng "),
            ("tieengs <<", "tiến"),
            ("Vieejt<<<<<", ""),
            ("ddi<<", ""),
            ("nguwowif<<", "ngư"),
            ("Haf Nooijdptj<<<<", "Hà Nội"),
            ("Haf Nooijdptj<<<<<", "Hà Nộ"),
        ]);
    }

    #[test]
    fn vietnamese_switched_by_hand_is_learned() {
        let Some(mut app) = App::vietnamese() else { return };
        assert_eq!(app.typed("dkssud~"), "dkssud");
        app.composer.end();
        app.text.clear();
        assert_eq!(app.typed("dkssud "), "dkssud ");
        app.composer.end();
        app.text.clear();
        // Korean, Vietnamese, English and round again, but only what makes sense.
        for (keys, want) in [("its", ["ít", "its", "ít"]), ("dof", ["dò", "앨", "dò"]), ("dkssud", ["안녕", "dkssud", "안녕"])] {
            let Some(mut app) = App::vietnamese() else { return };
            app.typed(keys);
            let round = want.map(|_| app.typed("~").to_string());
            let at = round.iter().position(|t| t == want[0]).unwrap();
            assert!(round[at..].iter().zip(want).all(|(a, b)| a == b), "{keys}: {round:?}");
        }
    }

    #[test]
    fn switching_by_hand_is_learned() {
        let Some(mut app) = App::new() else { return };
        let first = app.typed("workdptj ").to_string();
        app.composer.end();
        app.text.clear();
        let other = app.typed("workdptj~").to_string();
        assert_eq!([first.as_str(), other.as_str()], ["work에서 ", "재가에서"]);
        assert!(app.composer.take_learned() && !app.composer.take_learned());
        app.composer.end();
        app.text.clear();
        assert_eq!(app.typed("workdptj "), "재가에서 ");
        app.composer.end();
        app.text.clear();
        assert_eq!(app.typed("dkssud~"), "dkssud");
    }

    #[test]
    fn shift_held_from_capitals_switches_nothing() {
        let Some(mut app) = App::new() else { return };
        assert_eq!(app.typed("PR~"), "PR ");
        assert!(!app.composer.take_learned() && app.engine.user.is_empty());
    }

    #[test]
    fn nothing_changes_while_held() {
        let Some(mut app) = App::new() else { return };
        app.composer.hold();
        assert_eq!(app.typed("dkssu"), "dkssu");
        let outcome = app.composer.release(&app.engine);
        app.apply(outcome);
        assert_eq!(app.typed("d"), "안녕");
    }

    /// The composer and the app never disagree, whatever is pressed, and text
    /// that is long enough to be let go of stays.
    #[test]
    fn the_app_shows_what_the_composer_thinks() {
        random_keys(App::new(), "dkssudgktpdymeetingdptjworkto(~) <<<<  .'3QTA");
        random_keys(App::vietnamese(), "dkssudtieengsddwowjcfrxjaeou(~) <<<<  .'3QTA");
        random_keys(App::vietnamese(), "tieengsddwfa <<");
        random_keys(App::vietnamese(), "cosntoihdba  <<<");
    }

    fn random_keys(app: Option<App>, keys: &str) {
        let Some(mut app) = app else { return };
        let keys: Vec<char> = keys.chars().collect();
        let mut seed = 7u64;
        for _ in 0..6000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            app.typed(&keys[(seed >> 33) as usize % keys.len()].to_string());
            assert!(app.text.ends_with(&app.composer.screen), "{:?} / {:?}", app.text, app.composer.screen);
            assert!(app.composer.keys.len() <= MAX_KEYS + 1);
            assert_eq!(app.composer.render(&app.engine), app.composer.screen, "{:?}", app.composer.keys);
        }
    }

    #[test]
    fn long_text_stays() {
        let Some(mut app) = App::new() else { return };
        let want = "오늘 meeting에서 얘기한 내용 정리했습니다. ".repeat(12);
        let keys = hangul::keys_of(&want);
        assert_eq!(app.typed(&keys), want);
    }
}
