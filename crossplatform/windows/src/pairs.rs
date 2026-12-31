//! pairs.rs
//! The language pairs, the engine behind the active one, and loading the data
//! it needs. main.rs switches between them; hook.rs runs the active one.
//!
//! `ActivePair` is a plain enum rather than a trait. Every pair types into the
//! app and corrects with backspaces, but the ones with Japanese or Korean also
//! have a choice list, learning and a password check, and matching makes the compiler
//! point at every place that must care.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use jpk_compose::{Composer, Key, KoreanComposer, List, Outcome};
use jpkcore::viet::TelexOptions;
use jpkcore::{ko, loader, UserDict};
use novakey_core::TelexEngine;

use crate::packs::{self, Pack, Problem, Watch};

/// The language pairs the user can choose from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PairId {
    /// English + Vietnamese (the default).
    EnVi,
    /// English + Japanese.
    EnJa,
    /// Vietnamese + Japanese.
    ViJa,
    /// English + Korean.
    EnKo,
    /// Vietnamese + Korean.
    ViKo,
}

impl PairId {
    /// Every pair, in the order the menus list them.
    pub const ALL: [PairId; 5] = [PairId::EnVi, PairId::EnJa, PairId::ViJa, PairId::EnKo, PairId::ViKo];

    pub fn name(self) -> &'static str {
        match self {
            PairId::EnVi => "English + Vietnamese",
            PairId::EnJa => "English + Japanese",
            PairId::ViJa => "Vietnamese + Japanese",
            PairId::EnKo => "English + Korean",
            PairId::ViKo => "Vietnamese + Korean",
        }
    }

    /// What typing produces while the pair is on; off is always plain English.
    pub fn language(self) -> &'static str {
        match self {
            PairId::EnVi => "Vietnamese",
            PairId::EnJa => "Japanese",
            PairId::ViJa => "Vietnamese + Japanese",
            PairId::EnKo => "Korean",
            PairId::ViKo => "Vietnamese + Korean",
        }
    }

    /// `language`, in that language.
    pub fn native_language(self) -> &'static str {
        match self {
            PairId::EnVi => "Tiếng Việt",
            PairId::EnJa => "日本語",
            PairId::ViJa => "Việt + 日本語",
            PairId::EnKo => "한국어",
            PairId::ViKo => "Việt + 한국어",
        }
    }

    /// The letter or letters on the badge while the pair is on.
    pub fn badge(self) -> &'static str {
        match self {
            PairId::EnVi => "V",
            PairId::EnJa => "あ",
            PairId::ViJa => "VJ",
            PairId::EnKo => "한",
            PairId::ViKo => "VK",
        }
    }

    /// A short name for the status bar.
    pub fn code(self) -> &'static str {
        match self {
            PairId::EnVi => "VN",
            PairId::EnJa => "JP",
            PairId::ViJa => "VN/JP",
            PairId::EnKo => "KR",
            PairId::ViKo => "VN/KR",
        }
    }

    /// How the keys are read.
    pub fn input_mode(self) -> &'static str {
        match self {
            PairId::EnVi => "Telex",
            PairId::EnJa => "Romaji",
            PairId::ViJa => "Telex + Romaji",
            PairId::EnKo => "2-beolsik",
            PairId::ViKo => "Telex + 2-beolsik",
        }
    }

    /// Whether the pair has Vietnamese, so the Telex options matter.
    pub fn has_telex(self) -> bool {
        matches!(self, PairId::EnVi | PairId::ViJa | PairId::ViKo)
    }

    pub fn has_korean(self) -> bool {
        matches!(self, PairId::EnKo | PairId::ViKo)
    }

    /// Whether the pair reads whole sentences, with data that is downloaded.
    pub fn composes(self) -> bool {
        self != PairId::EnVi
    }

    pub fn to_u32(self) -> u32 {
        match self {
            PairId::EnVi => 0,
            PairId::EnJa => 1,
            PairId::ViJa => 2,
            PairId::EnKo => 3,
            PairId::ViKo => 4,
        }
    }

    pub fn from_u32(v: u32) -> Option<PairId> {
        PairId::ALL.into_iter().find(|p| p.to_u32() == v)
    }

    /// The file that keeps what the user taught this pair. One each: picks made
    /// against English don't suit Vietnamese. JPKeyboard used the same names.
    fn learning_file(self) -> &'static str {
        match self {
            PairId::ViJa => "user-vi.tsv",
            PairId::EnKo => "user-ko.tsv",
            PairId::ViKo => "user-vi-ko.tsv",
            PairId::EnVi | PairId::EnJa => "user.tsv",
        }
    }
}

pub enum ActivePair {
    /// English + Vietnamese: corrects the word being typed.
    InPlace(TelexEngine),
    /// The Japanese and Korean pairs: correct the sentence being typed.
    Compose(Box<ComposePair>),
}

/// The engine of a pair that composes, and what it is composing.
pub enum Brain {
    Japanese { engine: jpkcore::Engine, composer: Composer },
    Korean { engine: ko::Korean, composer: KoreanComposer },
}

pub struct ComposePair {
    pub brain: Brain,
    /// Where learning is saved. `None` if the file is there but unreadable, so
    /// that saving never replaces it.
    learning_path: Option<PathBuf>,
    /// Learned something since the last `take_unsaved`.
    unsaved: bool,
}

/// Learned words ready to be written, away from the hook thread.
pub struct Learning {
    path: PathBuf,
    text: String,
}

/// The same call on whichever composer it is.
macro_rules! each {
    ($pair:expr, $engine:ident, $composer:ident => $call:expr) => {
        match &mut $pair.brain {
            Brain::Japanese { engine: $engine, composer: $composer } => $call,
            Brain::Korean { engine: $engine, composer: $composer } => $call,
        }
    };
}

impl ComposePair {
    pub fn key(&mut self, key: Key) -> Outcome {
        each!(self, engine, composer => composer.key(engine, key))
    }

    pub fn is_composing(&self) -> bool {
        match &self.brain {
            Brain::Japanese { composer, .. } => composer.is_composing(),
            Brain::Korean { composer, .. } => composer.is_composing(),
        }
    }

    pub fn end(&mut self) {
        each!(self, _engine, composer => composer.end())
    }

    pub fn hold(&mut self) {
        each!(self, _engine, composer => composer.hold())
    }

    pub fn allow(&mut self) {
        each!(self, _engine, composer => composer.allow())
    }

    pub fn release(&mut self) -> Outcome {
        each!(self, engine, composer => composer.release(engine))
    }

    /// The open choice list. Korean has none: Shift+Space is its only choice.
    pub fn list(&self) -> Option<&List> {
        match &self.brain {
            Brain::Japanese { composer, .. } => composer.list(),
            Brain::Korean { .. } => None,
        }
    }

    pub fn set_telex(&mut self, options: TelexOptions) {
        match &mut self.brain {
            Brain::Japanese { engine, .. } => engine.vi.telex = options,
            Brain::Korean { engine, .. } => {
                if let Some(telex) = &mut engine.telex {
                    telex.options = options;
                }
            }
        }
    }

    fn user(&mut self) -> &mut UserDict {
        each!(self, engine, _composer => &mut engine.user)
    }

    /// Note what the composer just taught the engine. Returns whether there is
    /// something new to save.
    pub fn note_learned(&mut self) -> bool {
        let learned = each!(self, _engine, composer => composer.take_learned());
        self.unsaved |= learned;
        learned
    }

    /// Learning that has not been saved yet, if any.
    pub fn take_unsaved(&mut self) -> Option<Learning> {
        if !std::mem::take(&mut self.unsaved) {
            return None;
        }
        let path = self.learning_path.clone()?;
        Some(Learning { path, text: self.user().to_text() })
    }
}

/// One reader or writer of learning files at a time.
static LEARNING_FILES: Mutex<()> = Mutex::new(());

impl Learning {
    pub fn write(self) {
        let _lock = LEARNING_FILES.lock().unwrap_or_else(PoisonError::into_inner);
        // Nothing useful to do on failure; the next pick tries again.
        let _ = UserDict::write_text(&self.path, &self.text);
    }
}

// MARK: - Data packs

/// The pack both Japanese pairs need, and its files.
const JA_PACK: &str = "ja";
const JA_FILES: [&str; 3] = [loader::DICT_FILE, loader::LM_FILE, loader::ENLM_FILE];
/// The extra pack of Vietnamese + Japanese and Vietnamese + Korean.
const VI_PACK: &str = "vi-mixed";
const VI_FILES: [&str; 3] = ["vi/syllables.tsv", "vi/marked.tsv", "vi/vi.lm"];
/// The pack both Korean pairs need.
const KO_PACK: &str = "ko";
const KO_FILES: [&str; 3] = [ko::MODEL_FILE, ko::WORDS_FILE, ko::EXTRA_FILE];

/// `%APPDATA%\NovaKey`
fn app_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("NovaKey"))
}

/// The packs a pair needs, the main one first.
fn needed_packs(pair: PairId) -> Vec<Pack> {
    match pair {
        PairId::EnVi => vec![],
        PairId::EnJa => vec![Pack::pinned(JA_PACK, &JA_FILES)],
        PairId::ViJa => vec![Pack::pinned(JA_PACK, &JA_FILES), Pack::pinned(VI_PACK, &VI_FILES)],
        PairId::EnKo => vec![Pack::pinned(KO_PACK, &KO_FILES)],
        PairId::ViKo => vec![Pack::pinned(KO_PACK, &KO_FILES), Pack::pinned(VI_PACK, &VI_FILES)],
    }
}

/// Load a pair that composes: its engine and what the user taught it. Data that
/// is not installed is downloaded first. Even without that it takes about half a
/// second, so never call it on the hook or window thread.
pub fn load(pair: PairId, watch: &Watch) -> Result<ComposePair, Problem> {
    let dir = app_dir().ok_or_else(|| Problem::Failed("The app data folder could not be found.".into()))?;
    install_and_load(pair, &dir, &packs::base_url(), watch)
}

fn install_and_load(pair: PairId, app_dir: &Path, base_url: &str, watch: &Watch) -> Result<ComposePair, Problem> {
    let (packs, needed) = (app_dir.join("packs"), needed_packs(pair));
    packs::install_missing(&needed, &packs, base_url, watch)?;
    let first = match load_from(pair, app_dir) {
        Ok(ready) => return Ok(ready),
        Err(why) => why,
    };
    // The files are all there but unreadable: get them again, once.
    let removed = needed.iter().filter(|p| p.remove(&packs)).count();
    if removed == 0 {
        return Err(Problem::Failed(first));
    }
    packs::install_missing(&needed, &packs, base_url, watch)?;
    load_from(pair, app_dir).map_err(Problem::Failed)
}

fn load_from(pair: PairId, app_dir: &Path) -> Result<ComposePair, String> {
    let packs = app_dir.join("packs");
    let mut dirs = Vec::new();
    for pack in needed_packs(pair) {
        dirs.push(pack.find(&packs).ok_or("Its language data is not installed.")?);
    }
    let main = dirs.first().ok_or("It needs no language data.")?;
    let damaged = || format!("Its language data is damaged.\n\nFolder: {}", main.display());
    let brain = if pair.has_korean() {
        let engine = match dirs.get(1) {
            Some(vi) => ko::Korean::load_with_vietnamese(main, &vi.join(loader::VI_DIR)),
            None => ko::Korean::load(main),
        };
        let engine = engine.map_err(|_| damaged())?;
        Brain::Korean { engine, composer: KoreanComposer::new() }
    } else {
        Brain::Japanese { engine: load_japanese(main, dirs.get(1)).ok_or_else(damaged)?, composer: Composer::new() }
    };
    let mut ready = ComposePair { brain, learning_path: None, unsaved: false };

    let path = app_dir.join(pair.learning_file());
    let _lock = LEARNING_FILES.lock().unwrap_or_else(PoisonError::into_inner);
    import_learning(&app_dir.with_file_name("JPKeyboard").join(pair.learning_file()), &path);
    if let Ok(user) = UserDict::load(&path) {
        *ready.user() = user;
        ready.learning_path = Some(path);
    }
    Ok(ready)
}

/// `None` if a file is damaged.
fn load_japanese(ja: &Path, vi: Option<&PathBuf>) -> Option<jpkcore::Engine> {
    let engine = loader::load_engine_from(ja, vi.map(PathBuf::as_path)).ok()?;
    // The loader goes on without a word model it can't read. Here that means a
    // damaged file, and typing would be much worse for no visible reason.
    if engine.lm.is_none() || engine.en.lm.is_none() || (vi.is_some() && engine.vi.lm.is_none()) {
        return None;
    }
    Some(engine)
}

/// Start from what JPKeyboard learned, the first time only. Its file is copied,
/// never moved or changed.
fn import_learning(from: &Path, to: &Path) {
    if to.exists() || !from.is_file() {
        return;
    }
    let copy = || -> io::Result<()> {
        UserDict::write_text(to, &fs::read_to_string(from)?)
    };
    let _ = copy(); // without it the pair simply starts with nothing learned
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A fresh app data folder, removed when dropped.
    pub struct TempAppData(PathBuf);

    impl TempAppData {
        pub fn new(name: &str) -> TempAppData {
            let dir = std::env::temp_dir().join(format!("novakey-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("NovaKey")).unwrap();
            TempAppData(dir)
        }

        pub fn app_dir(&self) -> PathBuf {
            self.0.join("NovaKey")
        }

        /// Install the packs from `mixed/data`. False if they are not built
        /// there (they are not in git); tests that need them then skip.
        pub fn install_packs(&self) -> bool {
            let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../mixed/data");
            for (name, files) in [(JA_PACK, JA_FILES), (VI_PACK, VI_FILES), (KO_PACK, KO_FILES)] {
                for file in files {
                    let to = self.pack_dir(name, &files).join(file);
                    fs::create_dir_all(to.parent().unwrap()).unwrap();
                    if fs::copy(data.join(file), to).is_err() {
                        eprintln!("skipped: no {file} in {}", data.display());
                        return false;
                    }
                }
            }
            true
        }

        fn pack_dir(&self, name: &str, files: &[&str]) -> PathBuf {
            Pack::pinned(name, files).target(&self.app_dir().join("packs"))
        }

        pub fn load(&self, pair: PairId) -> Result<ComposePair, String> {
            load_from(pair, &self.app_dir())
        }
    }

    impl Drop for TempAppData {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// What the app shows after typing `keys`.
    fn typed(pair: &mut ComposePair, keys: &str) -> String {
        let mut app = String::new();
        for c in keys.chars() {
            let key = if c == ' ' { Key::Space } else { Key::Char(c) };
            match pair.key(key) {
                Outcome::PassThrough => app.push(c),
                Outcome::Handled => {}
                Outcome::Edit { backspaces, text } => {
                    (0..backspaces).for_each(|_| assert!(app.pop().is_some()));
                    app += &text;
                }
            }
        }
        app
    }

    #[test]
    fn ids_round_trip() {
        for pair in PairId::ALL {
            assert_eq!(PairId::from_u32(pair.to_u32()), Some(pair));
        }
        assert_eq!(PairId::from_u32(9), None);
    }

    #[test]
    fn missing_pack_is_an_error() {
        let data = TempAppData::new("missing");
        let error = data.load(PairId::EnJa).err().unwrap();
        assert!(error.contains("not installed"), "{error}");
    }

    #[test]
    fn loads_both_japanese_pairs() {
        let data = TempAppData::new("loads");
        if !data.install_packs() {
            return;
        }
        let mut en = data.load(PairId::EnJa).unwrap();
        assert_eq!(typed(&mut en, "ashitanomeetingha10jikaradesu."), "明日のmeetingは10時からです。");
        let mut vi = data.load(PairId::ViJa).unwrap();
        assert_eq!(typed(&mut vi, "tieengs Vieejt"), "tiếng Việt");

        // Vietnamese + Japanese needs its own pack too.
        fs::remove_dir_all(data.app_dir().join("packs").join(VI_PACK)).unwrap();
        assert!(data.load(PairId::ViJa).is_err());
        assert!(data.load(PairId::EnJa).is_ok());
    }

    #[test]
    fn loads_korean() {
        let data = TempAppData::new("korean");
        if !data.install_packs() {
            return;
        }
        let mut pair = data.load(PairId::EnKo).unwrap();
        assert_eq!(typed(&mut pair, "dhsmf meetingdptj qhkdy."), "오늘 meeting에서 봐요.");
        // What it learns goes to a file of its own.
        assert_ne!(pair.key(Key::ShiftSpace), Outcome::PassThrough);
        assert!(pair.note_learned());
        pair.take_unsaved().unwrap().write();
        assert!(data.app_dir().join("user-ko.tsv").is_file());
        assert!(!data.app_dir().join("user.tsv").exists());
        assert_eq!(data.load(PairId::EnKo).unwrap().user().len(), 1);
    }

    #[test]
    fn loads_vietnamese_with_korean() {
        let data = TempAppData::new("vi-ko");
        if !data.install_packs() {
            return;
        }
        let mut pair = data.load(PairId::ViKo).unwrap();
        assert_eq!(typed(&mut pair, "Haf Nooijdptj hopj meeting nhes"), "Hà Nội에서 họp meeting nhé");
        pair.end();
        // The Telex options count here too.
        assert_eq!(typed(&mut pair, "anh twf "), "anh twf ");
        pair.end();
        pair.set_telex(TelexOptions { quick: true, deferred: false });
        assert_eq!(typed(&mut pair, "anh twf "), "anh từ ");
        // What it learns goes to a file of its own.
        assert_ne!(pair.key(Key::ShiftSpace), Outcome::PassThrough);
        assert!(pair.note_learned());
        pair.take_unsaved().unwrap().write();
        assert!(data.app_dir().join("user-vi-ko.tsv").is_file());
        assert!(!data.app_dir().join("user-ko.tsv").exists());
    }

    /// A copy or download that was cut off must give an error, not a crash.
    #[test]
    fn cut_off_files_are_an_error() {
        let data = TempAppData::new("cut");
        if !data.install_packs() {
            return;
        }
        for (pack, file, pair) in [
            (JA_PACK, JA_FILES[0], PairId::EnJa),
            (JA_PACK, JA_FILES[1], PairId::EnJa),
            (JA_PACK, JA_FILES[2], PairId::EnJa),
            (VI_PACK, VI_FILES[2], PairId::ViJa),
            (KO_PACK, KO_FILES[0], PairId::EnKo),
            (VI_PACK, VI_FILES[2], PairId::ViKo),
        ] {
            let path = data.pack_dir(pack, &[]).join(file);
            let whole = fs::read(&path).unwrap();
            for keep in [0, 4, 100, whole.len() / 3, whole.len() * 9 / 10, whole.len() - 1] {
                fs::write(&path, &whole[..keep]).unwrap();
                let error = data.load(pair).err();
                assert!(error.is_some_and(|e| e.contains("damaged")), "{file} cut to {keep}");
            }
            fs::write(&path, whole).unwrap();
        }
    }

    /// The whole way, with the packs built by packs/build_packs.py.
    #[test]
    fn choosing_a_pair_installs_what_it_needs() {
        let zips = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/packs");
        if !zips.is_dir() {
            return eprintln!("skipped: run packs/build_packs.py first");
        }
        let server = crate::packs::tests::serve(move |path| match fs::read(zips.join(&path[1..])) {
            Ok(zip) => (200, zip.len(), zip),
            Err(_) => (404, 0, vec![]),
        });
        let hits = || server.hits.load(std::sync::atomic::Ordering::SeqCst);
        let watch = Watch { progress: &|_| (), cancelled: &|| false };
        let data = TempAppData::new("choose");
        let get = |pair, url: &str| install_and_load(pair, &data.app_dir(), url, &watch);

        let mut en = get(PairId::EnJa, &server.url).ok().unwrap();
        assert_eq!(typed(&mut en, "ashitanomeetingha10jikaradesu."), "明日のmeetingは10時からです。");
        assert_eq!(hits(), 1);
        // The other pair shares the Japanese pack.
        let mut vi = get(PairId::ViJa, &server.url).ok().unwrap();
        assert_eq!(typed(&mut vi, "tieengs Vieejt"), "tiếng Việt");
        assert_eq!(hits(), 2);
        let mut ko = get(PairId::EnKo, &server.url).ok().unwrap();
        assert_eq!(typed(&mut ko, "dkssudgktpdy"), "안녕하세요");
        assert_eq!(hits(), 3);
        // Both its packs are there already.
        let mut vi = get(PairId::ViKo, "http://127.0.0.1:1").ok().unwrap();
        assert_eq!(typed(&mut vi, "tieengs Vieejt, dkssudgktpdy"), "tiếng Việt, 안녕하세요");
        assert_eq!(hits(), 3);
        let nowhere = "http://127.0.0.1:1";
        assert!(get(PairId::EnJa, nowhere).is_ok(), "installed: no network needed");

        // Damaged files are replaced once.
        let dict = data.pack_dir(JA_PACK, &[]).join(JA_FILES[0]);
        fs::write(&dict, "junk").unwrap();
        assert!(get(PairId::EnJa, &server.url).is_ok());
        assert_eq!(hits(), 4);
        fs::write(&dict, "junk").unwrap();
        assert!(matches!(get(PairId::EnJa, nowhere), Err(Problem::Failed(_))));
    }

    #[test]
    fn learning_is_copied_from_jpkeyboard_once() {
        let data = TempAppData::new("learning");
        if !data.install_packs() {
            return;
        }
        let old = data.app_dir().with_file_name("JPKeyboard").join("user.tsv");
        let new = data.app_dir().join("user.tsv");
        let learned = |key: &str| {
            let mut user = UserDict::new();
            user.record(key, "機能", jpkcore::Kind::Ja, 1, 1, 5000, 100, None);
            user.to_text()
        };
        UserDict::write_text(&old, &learned("kinou")).unwrap();

        let mut pair = data.load(PairId::EnJa).unwrap();
        assert!(pair.user().find("kinou", "機能").is_some());
        assert!(pair.take_unsaved().is_none());
        assert_eq!(fs::read_to_string(&old).unwrap(), learned("kinou"));

        // From then on NovaKey's own file counts.
        UserDict::write_text(&old, &learned("other")).unwrap();
        pair.user().record("mine", "鉱山", jpkcore::Kind::Ja, 1, 1, 5000, 100, None);
        pair.unsaved = true;
        pair.take_unsaved().unwrap().write();
        let mut pair = data.load(PairId::EnJa).unwrap();
        assert!(pair.user().find("mine", "鉱山").is_some());
        assert!(pair.user().find("other", "機能").is_none());
        assert!(new.is_file());
    }

    #[test]
    fn unreadable_learning_is_never_overwritten() {
        let data = TempAppData::new("unreadable");
        if !data.install_packs() {
            return;
        }
        fs::write(data.app_dir().join("user.tsv"), [0xFF, 0xFE, 0x00]).unwrap();
        let mut pair = data.load(PairId::EnJa).unwrap();
        pair.unsaved = true;
        assert!(pair.take_unsaved().is_none());
    }
}
