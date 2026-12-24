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
pub mod lm;
pub mod loader;
pub mod pack;
pub mod romaji;
pub mod server;
pub mod user;
pub mod viet;

pub use dict::Dict;
pub use engine::{Conversion, EnParams, Engine, JaParams, Kind, Params, Segment, ViParams, Vietnamese, WordLang};
pub use lm::{Lm, LmParams};
pub use user::UserDict;
