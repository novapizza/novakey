//! pairs.rs
//! The language pairs, the engine behind the active one, and loading the data
//! it needs. main.rs switches between them; hook.rs runs the active one.
//!
//! `ActivePair` is a plain enum rather than a trait. Every pair types into the
//! app and corrects with backspaces, but the ones with Japanese also have a
//! choice list, learning and a password check, and matching makes the compiler
//! point at every place that must care.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use jpk_compose::Composer;
use jpkcore::{loader, UserDict};
use novakey_core::TelexEngine;

/// The language pairs the user can choose from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PairId {
    /// English + Vietnamese (the default).
    EnVi,
    /// English + Japanese.
    EnJa,
    /// Vietnamese + Japanese.
    ViJa,
}

impl PairId {
    /// Every pair, in the order the menus list them.
    pub const ALL: [PairId; 3] = [PairId::EnVi, PairId::EnJa, PairId::ViJa];

    pub fn name(self) -> &'static str {
        match self {
            PairId::EnVi => "English + Vietnamese",
            PairId::EnJa => "English + Japanese",
            PairId::ViJa => "Vietnamese + Japanese",
        }
    }

    /// What typing produces while the pair is on; off is always plain English.
    pub fn language(self) -> &'static str {
        match self {
            PairId::EnVi => "Vietnamese",
            PairId::EnJa => "Japanese",
            PairId::ViJa => "Vietnamese + Japanese",
        }
    }

    /// `language`, in that language.
    pub fn native_language(self) -> &'static str {
        match self {
            PairId::EnVi => "Tiếng Việt",
            PairId::EnJa => "日本語",
            PairId::ViJa => "Việt + 日本語",
        }
    }

    /// The letter or letters on the badge while the pair is on.
    pub fn badge(self) -> &'static str {
        match self {
            PairId::EnVi => "V",
            PairId::EnJa => "あ",
            PairId::ViJa => "VJ",
        }
    }

    /// A short name for the status bar.
    pub fn code(self) -> &'static str {
        match self {
            PairId::EnVi => "VN",
            PairId::EnJa => "JP",
            PairId::ViJa => "VN/JP",
        }
    }

    /// How the keys are read.
    pub fn input_mode(self) -> &'static str {
        match self {
            PairId::EnVi => "Telex",
            PairId::EnJa => "Romaji",
            PairId::ViJa => "Telex + Romaji",
        }
    }

    /// Whether the pair has Japanese, so it uses the sentence engine and its data.
    pub fn composes(self) -> bool {
        self != PairId::EnVi
    }

    pub fn to_u32(self) -> u32 {
        match self {
            PairId::EnVi => 0,
            PairId::EnJa => 1,
            PairId::ViJa => 2,
        }
    }

    pub fn from_u32(v: u32) -> Option<PairId> {
        PairId::ALL.into_iter().find(|p| p.to_u32() == v)
    }

    /// The file that keeps what the user taught this pair. One each: picks made
    /// against English don't suit Vietnamese. JPKeyboard used the same names.
    fn learning_file(self) -> &'static str {
        if self == PairId::ViJa {
            "user-vi.tsv"
        } else {
            "user.tsv"
        }
    }
}

pub enum ActivePair {
    /// English + Vietnamese: corrects the word being typed.
    InPlace(TelexEngine),
    /// The Japanese pairs: correct the sentence being typed.
    Compose(Box<ComposePair>),
}

pub struct ComposePair {
    pub engine: jpkcore::Engine,
    pub composer: Composer,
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

impl ComposePair {
    /// Note what the composer just taught the engine. Returns whether there is
    /// something new to save.
    pub fn note_learned(&mut self) -> bool {
        let learned = self.composer.take_learned();
        self.unsaved |= learned;
        learned
    }

    /// Learning that has not been saved yet, if any.
    pub fn take_unsaved(&mut self) -> Option<Learning> {
        if !std::mem::take(&mut self.unsaved) {
            return None;
        }
        Some(Learning { path: self.learning_path.clone()?, text: self.engine.user.to_text() })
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
/// The extra pack of Vietnamese + Japanese.
const VI_PACK: &str = "vi-mixed";
const VI_FILES: [&str; 3] = ["vi/syllables.tsv", "vi/marked.tsv", "vi/vi.lm"];

/// `%APPDATA%\NovaKey`
fn app_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("NovaKey"))
}

/// The installed version of a pack: the last folder under `packs\<name>` that
/// has every file.
fn find_pack(packs: &Path, name: &str, files: &[&str]) -> Option<PathBuf> {
    let mut versions: Vec<PathBuf> = fs::read_dir(packs.join(name))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|dir| files.iter().all(|f| dir.join(f).is_file()))
        .collect();
    versions.sort();
    versions.pop()
}

/// Load a pair that composes: its engine and what the user taught it. Takes
/// about half a second, so never call it on the hook or window thread. The
/// error is a sentence for the user.
pub fn load(pair: PairId) -> Result<ComposePair, String> {
    let dir = app_dir().ok_or("The app data folder could not be found.")?;
    load_from(pair, &dir)
}

fn load_from(pair: PairId, app_dir: &Path) -> Result<ComposePair, String> {
    let packs = app_dir.join("packs");
    let missing = |name: &str| {
        format!("Its language data is not installed.\n\nExpected in {}", packs.join(name).display())
    };
    let ja = find_pack(&packs, JA_PACK, &JA_FILES).ok_or_else(|| missing(JA_PACK))?;
    let vi = match pair {
        PairId::ViJa => {
            Some(find_pack(&packs, VI_PACK, &VI_FILES).ok_or_else(|| missing(VI_PACK))?)
        }
        _ => None,
    };

    let damaged = || format!("Its language data is damaged.\n\nFolder: {}", ja.display());
    let mut engine = loader::load_engine_from(&ja, vi.as_deref()).map_err(|_| damaged())?;
    // The loader goes on without a word model it can't read. Here that means a
    // damaged file, and typing would be much worse for no visible reason.
    if engine.lm.is_none() || engine.en.lm.is_none() || (vi.is_some() && engine.vi.lm.is_none()) {
        return Err(damaged());
    }

    let path = app_dir.join(pair.learning_file());
    let _lock = LEARNING_FILES.lock().unwrap_or_else(PoisonError::into_inner);
    import_learning(&app_dir.with_file_name("JPKeyboard").join(pair.learning_file()), &path);
    let learning_path = match UserDict::load(&path) {
        Ok(user) => {
            engine.user = user;
            Some(path)
        }
        Err(_) => None,
    };
    Ok(ComposePair { engine, composer: Composer::new(), learning_path, unsaved: false })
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
    use jpk_compose::{Key, Outcome};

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
            for (name, files) in [(JA_PACK, JA_FILES), (VI_PACK, VI_FILES)] {
                for file in files {
                    let to = self.app_dir().join("packs").join(name).join("1").join(file);
                    fs::create_dir_all(to.parent().unwrap()).unwrap();
                    if fs::copy(data.join(file), to).is_err() {
                        eprintln!("skipped: no {file} in {}", data.display());
                        return false;
                    }
                }
            }
            true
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
            match pair.composer.key(&mut pair.engine, key) {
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
        ] {
            let path = data.app_dir().join("packs").join(pack).join("1").join(file);
            let whole = fs::read(&path).unwrap();
            for keep in [0, 4, 100, whole.len() / 3, whole.len() * 9 / 10, whole.len() - 1] {
                fs::write(&path, &whole[..keep]).unwrap();
                let error = data.load(pair).err();
                assert!(error.is_some_and(|e| e.contains("damaged")), "{file} cut to {keep}");
            }
            fs::write(&path, whole).unwrap();
        }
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
        assert!(pair.engine.user.find("kinou", "機能").is_some());
        assert!(pair.take_unsaved().is_none());
        assert_eq!(fs::read_to_string(&old).unwrap(), learned("kinou"));

        // From then on NovaKey's own file counts.
        UserDict::write_text(&old, &learned("other")).unwrap();
        pair.engine.user.record("mine", "鉱山", jpkcore::Kind::Ja, 1, 1, 5000, 100, None);
        pair.unsaved = true;
        pair.take_unsaved().unwrap().write();
        let pair = data.load(PairId::EnJa).unwrap();
        assert!(pair.engine.user.find("mine", "鉱山").is_some());
        assert!(pair.engine.user.find("other", "機能").is_none());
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
