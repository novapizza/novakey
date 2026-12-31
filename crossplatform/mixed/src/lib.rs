//! Mixed Japanese/English conversion engine.
//!
//! The user types one continuous ASCII stream (romaji + English words, no mode
//! switching). The engine builds a lattice where every span can be a Japanese
//! dictionary word (via romaji), an English word kept as-is, a number, or a
//! symbol, and picks the cheapest path with Viterbi over Mozc's POS
//! connection costs.

pub mod builder;
pub mod dict;
pub mod dicttest;
pub mod engine;
pub mod ko;
pub mod lm;
pub mod loader;
pub mod pack;
pub mod romaji;
pub mod server;
pub mod user;
pub mod viet;

pub use dict::Dict;
pub use engine::{Conversion, EnParams, Engine, JaParams, Kind, Params, Segment, ViParams, Vietnamese, WordLang};
pub use ko::Korean;
pub use lm::{Lm, LmParams};
pub use user::UserDict;

/// Whether one Backspace removes each character of `text`. Text is corrected in
/// place with counted backspaces, so words with rare characters that apps erase
/// in other ways (kanji outside the basic plane, combining marks) are not used.
pub fn erasable(text: &str) -> bool {
    text.chars().all(|c| !matches!(c as u32, 0x300..=0x36F | 0x200D | 0x3099 | 0x309A | 0xFE00..=0xFE0F | 0x10000..))
}
