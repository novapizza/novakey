//! Load the engine the way the apps ship it: the dictionary and both
//! word-pair models from one data folder, with the production defaults
//! (the same values `jpk` uses when no `JPK_*` variable is set).
//!
//! Data folder layout:
//!   jpk.dict, jpk.lm, jpk.enlm      Japanese + English (always)
//!   vi/syllables.tsv, vi/vi.lm      Vietnamese, for the VN + JP pair

use crate::{Dict, Engine, Lm, Vietnamese, WordLang};
use std::io;
use std::path::Path;

/// Files expected in the data folder.
pub const DICT_FILE: &str = "jpk.dict";
pub const LM_FILE: &str = "jpk.lm";
pub const ENLM_FILE: &str = "jpk.enlm";
/// Subfolder with the Vietnamese data (`jpk train-vi`).
pub const VI_DIR: &str = "vi";

/// Loads `jpk.dict` (required), `jpk.enlm` and `jpk.lm` (optional) from
/// `data_dir`. A model that is missing or does not match the dictionary is
/// skipped, as in the CLI.
pub fn load_engine(data_dir: &Path) -> io::Result<Engine> {
    load_engine_pair(data_dir, WordLang::English)
}

/// Like `load_engine`, for a language pair: `WordLang::Vietnamese` also
/// loads `vi/` and makes Vietnamese the word language next to Japanese.
pub fn load_engine_pair(data_dir: &Path, word_lang: WordLang) -> io::Result<Engine> {
    load_engine_from(data_dir, (word_lang == WordLang::Vietnamese).then_some(data_dir))
}

/// Like `load_engine_pair`, with the Vietnamese data (`vi/`) in a folder of its
/// own. `Some` makes Vietnamese the word language, `None` English.
pub fn load_engine_from(data_dir: &Path, vi_data_dir: Option<&Path>) -> io::Result<Engine> {
    let dict = Dict::load(&data_dir.join(DICT_FILE))?;
    let mut engine = Engine::new(dict);
    if let Some(vi) = vi_data_dir {
        engine.vi = Vietnamese::load(&vi.join(VI_DIR))?;
        engine.word_lang = WordLang::Vietnamese;
    }
    if let Ok(elm) = Lm::load(&data_dir.join(ENLM_FILE)) {
        if elm.uni.len() == engine.dict.en_words.len() + 2 {
            engine.en.lm = Some(elm);
        }
    }
    // ASCII-surface penalty applies even without a model.
    engine.set_lm(None, 0.0, 0, 1500, 0);
    if let Ok(lm) = Lm::load(&data_dir.join(LM_FILE)) {
        engine.lm_en_class = true;
        engine.set_lm(Some(lm), 300.0, 2500, 1500, 2000);
    }
    Ok(engine)
}
